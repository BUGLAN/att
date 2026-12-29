//! 历史授权只从本轮主动指令解析。模型不能更换查询词、日期、记录 ID 或扩大权限。
use super::{invalid, too_long, AssistantSettings, Material};
use crate::clipboard::ListQuery;
use crate::llm::errors::LlmError;
use crate::records::{parse_record_time, RecordFilter};
use crate::state::CoreState;
use chrono::{Local, NaiveDate, Timelike};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, Clone, Default)]
pub(super) struct Scope {
    pub records: bool,
    pub clipboard: bool,
    date: Option<NaiveDate>,
    hours: Option<(u32, u32)>,
    query: String,
    latest: Option<usize>,
    optimized: bool,
}

fn has(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

fn denied(message: &str) -> LlmError {
    LlmError::plain("history_denied", message)
}

impl Scope {
    pub fn empty(&self) -> bool {
        !self.records && !self.clipboard
    }

    pub fn from_request(req: &super::Request, settings: &AssistantSettings) -> Result<Self, LlmError> {
        // 用户手动附上的记录可直接使用。没有查询要求时不能借“整理这段录音”扩大到历史。
        if req.materials.iter().any(|m| m.source == "record")
            && has(&req.instruction, &["这段录音", "这条录音", "这些录音", "上面", "所选录音", "选中", "已添加"])
            && !has(&req.instruction, &["查找", "查询", "搜索", "调出"])
        {
            return Ok(Self::default());
        }
        Self::from_instruction(&req.instruction, settings)
    }

    fn from_instruction(text: &str, settings: &AssistantSettings) -> Result<Self, LlmError> {
        // 普通口述以及“解释这句提示词”等内容不能单凭出现“录音”获准读取历史。
        if has(
            text,
            &[
                "禁止",
                "无需",
                "不要",
                "这句话",
                "这段提示词",
                "举例",
                "示例",
                "怎么查",
                "如何查",
                "怎么找",
                "如何找",
                "解释一下",
                "翻译这句",
                "改写这句",
                "不许",
                "不需要",
                "别查",
                "别读",
                "不允许",
                "不用",
                "不读取",
                "请勿",
                "不查",
            ],
        ) {
            return Ok(Self::default());
        }
        static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[「“"]([^」”"]+)[」”"]"#).unwrap());
        let command = QUOTED.replace_all(text, "");
        let command = command.as_ref();
        let records = has(command, &["录音", "转写记录", "转录记录"]);
        let clipboard = has(command, &["剪贴板历史", "剪贴板记录", "历史剪贴板", "剪贴板里之前", "剪贴板中之前"]);
        if !(records || clipboard)
            || !has(
                command,
                &[
                    "找", "查", "获取", "搜", "读取", "拿", "整理", "合并", "把", "将", "总结", "结合", "提取", "使用",
                    "汇总", "列出", "分析", "调出", "调取",
                ],
            )
        {
            return Ok(Self::default());
        }
        if records && !settings.allow_records {
            return Err(denied("未允许助手查询录音记录。请在设置中开启，或手动添加指定记录"));
        }
        if clipboard && !settings.allow_clipboard {
            return Err(denied("未允许助手查询剪贴板历史。请在设置中开启，或手动添加指定条目"));
        }
        let today = Local::now().date_naive();
        static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{4}-\d\d-\d\d").unwrap());
        let date = if command.contains("今天") || command.contains("今日") {
            Some(today)
        } else if command.contains("昨天") || command.contains("昨日") {
            today.pred_opt()
        } else if let Some(m) = DATE.find(command) {
            Some(NaiveDate::parse_from_str(m.as_str(), "%Y-%m-%d").map_err(|_| invalid("请指定有效的查询日期"))?)
        } else {
            None
        };
        let hours = if has(text, &["上午", "早上"]) {
            Some((0, 12))
        } else if text.contains("下午") {
            Some((12, 18))
        } else if text.contains("晚上") {
            Some((18, 24))
        } else {
            None
        };
        static TOPIC: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?:关于|包含|含有|关键词为?|主题为?|有关|带有)[：:\s]*[「“"《]?([^，,。；;？！\n」”"》]{1,80}?)(?:的(?:所有|几条|几段|全部)?(?:录音|转写记录|剪贴板|内容|条目)|[」”"》，,。；;？！]|$)"#).unwrap()
        });
        let query = TOPIC.captures(text).map_or(String::new(), |v| v[1].trim().to_string());
        static LATEST: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:最近|最新|最后|上|刚才)(?:的)?(\d+|[一二两三四五六七八九十])?(?:次|个|条|段)?(?:的)?(?:录音|转写记录|剪贴板)").unwrap()
        });
        let latest = LATEST
            .captures(command)
            .map(|c| {
                let n = c.get(1).map_or("1", |m| m.as_str());
                let number = if n == "两" {
                    2
                } else if let Some(i) = "一二三四五六七八九十".chars().position(|d| n.starts_with(d)) {
                    i + 1
                } else {
                    n.parse().unwrap_or(0)
                };
                if !(1..=super::MAX_MATERIALS).contains(&number) {
                    return Err(too_long("请指定 1 到 16 条记录"));
                }
                Ok(number)
            })
            .transpose()?;
        if date.is_none() && latest.is_none() && query.is_empty() {
            return Err(LlmError::plain(
                "scope_required",
                "请在指令中指定来源和范围，例如“整理今天关于落墨的录音”或“查找包含「需求」的剪贴板历史”",
            ));
        }
        Ok(Self { records, clipboard, date, hours, query, latest, optimized: text.contains("优化稿") })
    }

    pub fn check(&self, settings: &AssistantSettings, records: bool) -> Result<(), LlmError> {
        if !settings.enabled
            || if records {
                !(self.records && settings.allow_records)
            } else {
                !(self.clipboard && settings.allow_clipboard)
            }
        {
            return Err(denied("本次任务未获准读取此来源，或读取权限已经关闭"));
        }
        Ok(())
    }

    /// 返回内存快照，编号仅本次任务有效。模型无权提供真实仓库 ID。
    pub fn search(&self, core: &CoreState, records: bool) -> Result<Vec<Material>, LlmError> {
        self.check(&core.read_settings(|s| s.assistant.clone()), records)?;
        let needle = self.query.to_lowercase();
        let mut matches = Vec::new();
        let mut consider = |when: &str, body: &str| {
            let Some(stamp) = parse_record_time(when) else { return };
            if body.trim().is_empty()
                || self.date.is_some_and(|d| stamp.date_naive() != d)
                || self.hours.is_some_and(|(a, b)| !(a..b).contains(&stamp.hour()))
                || (!needle.is_empty() && !body.to_lowercase().contains(&needle))
            {
                return;
            }
            let label = if records {
                if self.optimized {
                    "录音优化稿"
                } else {
                    "录音原稿"
                }
            } else {
                "剪贴板"
            };
            matches.push((
                stamp,
                Material {
                    source: if records { "record" } else { "clipboard" }.into(),
                    label: format!("{label} {}", stamp.format("%Y-%m-%d %H:%M:%S")),
                    text: body.into(),
                },
            ));
        };
        if records {
            let filter = RecordFilter {
                query: self.query.clone(),
                date_from: self.date,
                date_to: self.date,
                ..Default::default()
            };
            for item in core.records.filtered(&filter) {
                if item.source_file.is_some() || (item.audio_path.is_empty() && item.duration <= 0.0) {
                    continue;
                }
                let body = if self.optimized { item.optimized_text } else { item.raw_text };
                if let Some(body) = body {
                    consider(&item.created_at, &body);
                }
            }
        } else {
            let query = ListQuery { query: Some(self.query.clone()), limit: usize::MAX, ..Default::default() };
            for item in core.clipboard.list_page(&query).0 {
                if item.item_type != "image" {
                    consider(&item.updated_at, &item.content);
                }
            }
        }
        matches.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        if let Some(n) = self.latest {
            matches.truncate(n);
        }
        if matches.len() > super::MAX_MATERIALS {
            return Err(too_long("匹配超过 16 条，请缩小日期或关键词范围"));
        }
        Ok(matches.into_iter().map(|(_, item)| item).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn 查询必须有来源_范围_权限() {
        let mut settings = AssistantSettings::default();
        assert!(Scope::from_instruction("查询今天的录音", &settings).is_err());
        settings.allow_records = true;
        assert!(Scope::from_instruction("查找剪贴板历史里包含「落墨」的内容", &settings).is_err());
        assert!(Scope::from_instruction("把我的录音整理一下", &settings).is_err());
        assert!(Scope::from_instruction("不要查询昨天的录音", &settings).unwrap().empty());
        assert!(Scope::from_instruction("帮我解释「整理今天的录音」", &settings).unwrap().empty());
        let scope =
            Scope::from_instruction("把我今天上午关于落墨的录音找出来，结合当前剪贴板整理需求", &settings).unwrap();
        assert!(scope.records && !scope.clipboard);
        assert_eq!(scope.query, "落墨");
        assert_eq!(scope.hours, Some((0, 12)));
        assert_eq!(Scope::from_instruction("整理最近一次录音", &settings).unwrap().latest, Some(1));
        assert_eq!(Scope::from_instruction("总结最近三条录音", &settings).unwrap().latest, Some(3));
        settings.allow_records = false;
        assert!(scope.check(&settings, true).is_err());
    }
}

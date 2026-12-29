//! 调度器可读取本次授权范围内的文字，仅能返回预览。此层不能访问桌面句柄或执行系统操作。
use super::history::Scope;
use super::{generate, invalid, resolve_skill, too_long, AssistantSettings, Material, Request};
use crate::llm::errors::LlmError;
use crate::llm::tools::{self, Tool};
use crate::skills;
use crate::state::CoreState;
use serde_json::{json, Value};
use tokio::sync::Mutex;

const BRIEF:&str="你是落墨文字助手。根据用户本轮要求调用工具完成文字任务。能够直接回答就直接给出结果，不复述步骤。需要历史时先按来源搜索，再按本次返回的编号取得正文，不能自拟记录或扩大范围。若缺少指定来源、搜索无结果或需要用户消除歧义，使用 ask_user 明确询问。技能执行会使用当前用户要求、当前材料和已读取正文。按用户要求保留原文中的专名、路径、数字和代码。";

fn tool(name: &str, description: &str, fields: Value) -> Tool {
    let required: Vec<_> = fields.as_object().expect("静态工具定义必须使用对象").keys().collect();
    Tool {
        name: name.into(),
        description: description.into(),
        parameters: json!({
            "type":"object","properties":fields,"required":required,"additionalProperties":false
        }),
    }
}

fn available(req: &Request, scope: &Scope) -> Vec<Tool> {
    let mut tools = vec![
        tool("list_skills", "列出用户授权助手使用的技能及其 ID", json!({})),
        tool(
            "run_skill",
            "用 list_skills 返回的技能处理材料。多次执行时额外包含上一步结果",
            json!({"skill_id":{"type":"string","minLength":1}}),
        ),
        tool(
            "ask_user",
            "要求不清楚或缺少材料时，向用户提一个简短问题并结束当前任务",
            json!({"question":{"type":"string","minLength":1,"maxLength":500}}),
        ),
    ];
    if !req.text.is_empty() {
        tools.push(tool("get_selection", "读取用户本次提供的选区", json!({})));
    }
    if !req.history.is_empty() {
        tools.push(tool("get_session_context", "查看本轮对话", json!({})));
    }
    if req.materials.iter().any(|m| m.source == "clipboard") {
        tools.push(tool("get_clipboard", "读取用户本次主动提供的剪贴板材料", json!({})));
    }
    let item = json!({"index":{"type":"integer","minimum":1,"maximum":super::MAX_MATERIALS}});
    if scope.records {
        tools.push(tool(
            "search_records",
            "仅按本次用户指令指定的日期、主题或最近条数搜索录音，返回编号 index",
            json!({}),
        ));
        tools.push(tool("get_record", "读取 search_records 的一个 index 对应的正文", item.clone()));
    }
    if scope.clipboard {
        tools.push(tool("search_clipboard", "仅按本次用户指令指定的范围搜索剪贴板历史，返回编号 index", json!({})));
        tools.push(tool("get_clipboard_item", "读取 search_clipboard 返回的一个 index 对应的正文", item));
    }
    tools
}

#[derive(Default)]
struct Materials {
    records: Vec<Material>,
    clipboard: Vec<Material>,
    used: Vec<Material>,
    last: Option<Material>,
}

struct Task<'a> {
    core: &'a CoreState,
    req: &'a Request,
    scope: Scope,
    emit: &'a (dyn Fn(Value) + Sync),
}

impl Task<'_> {
    fn status(&self, text: &str) {
        (self.emit)(json!({"type":"status","text":text}));
    }

    async fn invoke(&self, state: &mut Materials, name: &str, args: Value) -> Result<String, LlmError> {
        let settings = self.core.read_settings(|s| s.assistant.clone());
        if !settings.enabled {
            return Err(LlmError::plain("assistant_disabled", "助手已关闭"));
        }
        match name {
            "ask_user" => {
                Err(LlmError::plain("ask_user", args["question"].as_str().ok_or_else(|| invalid("缺少问题"))?))
            }
            "get_selection" => Ok(self.req.text.clone()),
            "get_clipboard" => {
                Ok(json!(self.req.materials.iter().filter(|m| m.source == "clipboard").collect::<Vec<_>>()).to_string())
            }
            "get_session_context" => Ok(json!(self
                .req
                .history
                .iter()
                .map(|t| json!({"question":t.question,"answer":t.answer}))
                .collect::<Vec<_>>())
            .to_string()),
            "search_records" | "search_clipboard" => {
                let records = name == "search_records";
                self.status(if records {
                    "正在查找指定录音…"
                } else {
                    "正在查找指定剪贴板历史…"
                });
                let result = if records { &mut state.records } else { &mut state.clipboard };
                *result = self.scope.search(self.core, records)?;
                self.status(&format!("找到 {} 条匹配记录", result.len()));
                let matches: Vec<_> = result
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        json!({
                            "index":i+1,"label":item.label,"chars":item.text.chars().count()
                        })
                    })
                    .collect();
                Ok(json!(matches).to_string())
            }
            "get_record" | "get_clipboard_item" => {
                let records = name == "get_record";
                self.scope.check(&settings, records)?;
                let source = if records { &state.records } else { &state.clipboard };
                let item = args["index"]
                    .as_u64()
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| source.get(i as usize))
                    .ok_or_else(|| invalid("需要先在本次搜索结果中选择有效编号"))?;
                let count = item.text.chars().count();
                if count > super::MAX_SOURCE_CHARS
                    || self.req.chars() + state.used.iter().map(|m| m.text.chars().count()).sum::<usize>() + count
                        > super::MAX_CHAT_CHARS
                {
                    return Err(too_long("已选择的记录过长，请缩小查询范围或手动添加材料"));
                }
                (self.emit)(json!({"type":"status","text":format!("已读取 {}",item.label),"source":item.label}));
                state.used.push(item.clone());
                Ok(json!(item).to_string())
            }
            "list_skills" => {
                let allowed: Vec<_> = skills::catalog(self.core)
                    .iter()
                    .filter(|s| s.enabled && s.agent && self.req.allows(s))
                    .map(|s| json!({"skill_id":s.id,"name":s.name,"description":s.description}))
                    .collect();
                self.status("正在选择技能…");
                Ok(json!(allowed).to_string())
            }
            "run_skill" => {
                let catalog = skills::catalog(self.core);
                let skill = resolve_skill(&catalog, args["skill_id"].as_str().unwrap_or_default())?;
                if !skill.agent {
                    return Err(LlmError::plain("skill_denied", "该技能未授权助手调用"));
                }
                // 撤权后先前读过的材料也不可再发往技能的独立模型。
                for material in &state.used {
                    self.scope.check(&settings, material.source == "record")?;
                }
                let mut next = self.req.clone();
                next.materials.extend(state.used.clone());
                next.materials.extend(state.last.clone());
                next.validate()?;
                (self.emit)(json!({"type":"skill","name":skill.name,"skill_id":skill.id}));
                self.status(&format!("正在使用{}…", skill.name));
                let mut result = String::new();
                let model = next.requested_model().or(skill.model_id.as_deref());
                generate(self.core, &next, Some(skill), model, |part| result.push_str(part)).await?;
                state.last =
                    Some(Material { label: skill.name.clone(), source: "session".into(), text: result.clone() });
                Ok(result)
            }
            _ => Err(LlmError::plain("tool_denied", "本次任务未授权此工具")),
        }
    }
}

pub(super) async fn execute(
    core: &CoreState,
    req: &Request,
    model: Option<&str>,
    settings: &AssistantSettings,
    scope: Scope,
    emit: &(impl Fn(Value) + Sync),
) -> Result<(), LlmError> {
    let tools = available(req, &scope);
    let task = Task { core, req, scope, emit };
    let state = Mutex::new(Materials::default());
    task.status("正在分析要求…");
    let delta = |text: &str| emit(json!({"type":"delta","text":text}));
    let result = tools::run(
        core,
        model,
        req.messages(BRIEF),
        tools,
        settings.max_calls,
        |name, args| {
            let task = &task;
            let state = &state;
            async move {
                let mut data = state.lock().await;
                task.invoke(&mut data, &name, args).await
            }
        },
        delta,
    )
    .await;
    match result {
        Err(e) if e.code == "ask_user" => {
            delta(&e.user_message);
            Ok(())
        }
        other => other,
    }
}

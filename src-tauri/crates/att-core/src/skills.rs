//! 技能目录在读取时组装。旧预设保留原 ID、名称和正文，助手专用提示词不进入录音预设库。

use crate::{prompts::Preset, settings::UserSettings, state::CoreState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const INPUTS: &[&str] = &["selection", "recording", "clipboard", "record", "session"];
const OUTPUTS: &[&str] = &["preview", "replace", "copy", "insert", "chat"];

/// 只存覆盖项，未改动的字段继续跟随内置定义。空关键词列表表示用户明确清空。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favorite: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
}

/// 按 ID、字段合并，避免移动一行时改写提示词、模型或其他技能的开关。null 恢复默认。
pub(crate) fn apply_patch(settings: &mut UserSettings, patch: &Value) -> Result<(), String> {
    let configs = &mut settings.skills;
    for (id, value) in patch.as_object().ok_or("技能设置必须是对象")? {
        if value.is_null() {
            configs.remove(id);
            continue;
        }
        let mut merged =
            serde_json::to_value(configs.get(id).cloned().unwrap_or_default()).map_err(|_| "无法读取技能设置")?;
        for (field, value) in value.as_object().ok_or("技能选项必须是对象")? {
            merged[field] = value.clone();
        }
        let mut config: SkillConfig = serde_json::from_value(merged).map_err(|_| "技能选项类型有误")?;
        config.icon = config.icon.map(|v| v.trim().to_string()).filter(|s| !s.is_empty());
        if config.icon.as_ref().is_some_and(|v| v.chars().count() != 1 || v.contains(char::is_control)) {
            return Err("图标请填写一个字或一个符号".into());
        }
        if let Some(list) = config.keywords.as_mut() {
            let mut seen = std::collections::HashSet::new();
            for word in list.iter_mut() {
                *word = word.trim().to_owned();
            }
            list.retain(|s| !s.is_empty() && seen.insert(s.to_lowercase()));
        }
        if config.output.as_deref().is_some_and(|output| !OUTPUTS.contains(&output)) {
            return Err("请选择有效的技能输出方式".into());
        }
        if let Some(inputs) = &config.inputs {
            if inputs.is_empty() || inputs.iter().any(|input| !INPUTS.contains(&input.as_str())) {
                return Err("请至少选择一种有效的技能输入来源".into());
            }
        }
        config.model_id = config.model_id.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
        // 翻译模型沿用划词翻译的设置，避免两个页面各自持有一份。
        if id == "translate" && value.get("model_id").is_some() {
            settings.translate_model_id = config.model_id.take();
        }
        if config == SkillConfig::default() {
            configs.remove(id);
        } else {
            configs.insert(id.clone(), config);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub prompt: String,
    pub is_builtin: bool,
    pub is_preset: bool,
    pub enabled: bool,
    pub keywords: Vec<String>,
    pub agent: bool,
    pub model_id: Option<String>,
    pub output: String,
    pub inputs: Vec<String>,
    pub favorite: bool,
    pub order: i32,
}

struct Builtin {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    keywords: &'static [&'static str],
    prompt: &'static str,
}

const BUILTINS: &[Builtin] = &[
    Builtin {
        id: "translate",
        name: "翻译",
        description: "按划词翻译的语言和模式查词、翻译或解读。",
        keywords: &["翻译", "译成", "翻成"],
        prompt: "单词、短语或术语给出常用释义，句子和段落给出自然完整的译文。保留原文分段、代码和链接。",
    },
    Builtin {
        id: "summary",
        name: "摘要",
        description: "提炼主要结论、关键事实和待解决的问题。",
        keywords: &["摘要", "总结", "概括", "提炼"],
        prompt: "用原文语言概括材料。先用一句话说明主旨，再列出关键依据、数据与尚未解决的问题。仅保留材料有支持的内容，区分事实和推测。只输出摘要。",
    },
    Builtin {
        id: "format",
        name: "整理排版",
        description: "校正标点、空格和分段，保留原意与措辞。",
        keywords: &["排版", "格式化", "分段"],
        prompt: "整理文本的标点、空格、换行和分段，统一列表缩进。保留原文措辞、语言、信息顺序、数字和代码。不总结、不扩写，只输出整理后的正文。",
    },
    Builtin {
        id: "markdown",
        name: "转为 Markdown",
        description: "按内容组织标题、列表、表格与代码块。",
        keywords: &["Markdown", "转为 MD"],
        prompt: "把材料转换为规范的 Markdown。按原文层次选择标题和列表，表格仅用于结构化数据，代码使用带语言标记的围栏。保留原文语言、全部事实和链接。只输出 Markdown 正文，全文外不加代码围栏。",
    },
    Builtin {
        id: "notes",
        name: "学习笔记",
        description: "梳理概念、例子和复习问题，便于回顾。",
        keywords: &["学习笔记", "做笔记", "复习"],
        prompt: "根据材料生成简洁的中文学习笔记。先写主题，按概念整理要点、原文术语和例子，最后给出一至三个能从材料中回答的自测问题。外语材料保留关键原文并附中文释义。用 Markdown，不编造信息。",
    },
];

fn translation_prompt(settings: &UserSettings, rules: &str) -> String {
    use crate::translate::language_name;
    let source = language_name(&settings.translate_source_lang).unwrap_or("自动识别");
    let target = language_name(&settings.translate_target_lang).unwrap_or("简体中文");
    let explain = language_name(&settings.translate_explain_lang).unwrap_or("简体中文");
    let mut prompt = format!("原文语言：{source}。目标语言：{target}。{rules}");
    if settings.translate_mode == "learn" {
        prompt.push_str(&format!("译文之后用{explain}简要解读词义、用法或关键概念。"));
    } else {
        prompt.push_str("只输出翻译结果。");
    }
    prompt
}

fn preset_metadata(id: &str) -> (&'static str, &'static [&'static str]) {
    match id {
        "preset-通用优化" => ("去掉口头禅和重复，整理为通顺的书面文字。", &["优化", "润色", "整理口述"]),
        "preset-程序员模式" => ("校正技术术语、字段名和版本号，整理开发说明。", &["程序员模式", "整理技术文档"]),
        "preset-结构化整理" => ("理清需求、任务清单和操作步骤的层级。", &["整理需求", "列清单", "结构化整理"]),
        "preset-会议记录" => ("从会议口述中梳理结论、待办和待确认事项。", &["会议记录", "会议纪要"]),
        "preset-文案优化" => ("改善文案的措辞和节奏，保留原有卖点。", &["优化文案", "润色文案"]),
        "preset-小说创作" => ("统一小说的人名、地名与叙事风格，保留原情节。", &["小说创作", "润色小说"]),
        "preset-Agent 提示词" => {
            ("将指令草稿整理成编程助手能执行和验证的提示词。", &["优化提示词", "优化 Agent 指令"])
        }
        _ => ("", &[]),
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

pub fn enabled(settings: &UserSettings, id: &str) -> bool {
    settings.skills.get(id).and_then(|config| config.enabled).unwrap_or(true)
}

/// 关键词在所有已启用技能中唯一。旧版同名预设仍能编辑。
pub(crate) fn validate_keywords(skills: &[Skill]) -> Result<(), String> {
    let mut assigned = std::collections::HashMap::new();
    for skill in skills.iter().filter(|s| s.enabled) {
        for key in &skill.keywords {
            if let Some(other) = assigned.insert(key.to_lowercase(), &skill.name) {
                return Err(format!("关键词「{key}」同时用于「{other}」和「{}」，请更换", skill.name));
            }
        }
    }
    Ok(())
}

pub(crate) fn accepts(settings: &UserSettings, id: &str, source: &str) -> bool {
    enabled(settings, id)
        && settings
            .skills
            .get(id)
            .and_then(|s| s.inputs.as_ref())
            .is_none_or(|inputs| inputs.iter().any(|s| s == source))
}

/// 包含停用项，供管理页重新启用。执行端必须检查 enabled。
pub fn catalog(core: &CoreState) -> Vec<Skill> {
    let presets = core.prompt_library().load_all();
    core.read_settings(|settings| with_settings(presets, settings))
}

/// 已持有设置锁的调用方直接使用设置快照，避免重复加锁。
pub fn with_settings(presets: Vec<Preset>, settings: &UserSettings) -> Vec<Skill> {
    let mut skills = Vec::new();
    let defaults = SkillConfig::default();
    let mut add = |id: String, name: String, prompt: String, is_builtin: bool, builtin: Option<&Builtin>| {
        let config = settings.skills.get(&id).unwrap_or(&defaults);
        let (description, keywords) =
            builtin.map_or_else(|| preset_metadata(&id), |item| (item.description, item.keywords));
        let model_id = if id == "translate" { settings.translate_model_id.clone() } else { config.model_id.clone() };
        skills.push(Skill {
            enabled: enabled(settings, &id),
            id,
            name,
            prompt,
            is_builtin,
            is_preset: builtin.is_none(),
            icon: config.icon.clone().unwrap_or_default(),
            description: config.description.clone().unwrap_or_else(|| description.to_string()),
            keywords: config.keywords.clone().unwrap_or_else(|| strings(keywords)),
            // 自定义提示词需用户显式允许才参与自动调用。
            agent: config.agent.unwrap_or(is_builtin),
            model_id,
            output: config.output.clone().unwrap_or_else(|| "preview".into()),
            inputs: config.inputs.clone().unwrap_or_else(|| {
                INPUTS
                    .iter()
                    .filter(|input| builtin.is_none() || **input != "recording")
                    .map(|input| input.to_string())
                    .collect()
            }),
            favorite: config.favorite.unwrap_or(false),
            order: config.order.unwrap_or(0),
        });
    };
    for item in BUILTINS {
        let prompt =
            if item.id == "translate" { translation_prompt(settings, item.prompt) } else { item.prompt.into() };
        add(item.id.into(), item.name.into(), prompt, true, Some(item));
    }
    for preset in presets {
        add(preset.id, preset.name, preset.template, preset.is_builtin, None);
    }
    skills.sort_by_key(|s| (!s.favorite, s.order));
    skills
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{prompts::PresetDraft, Platform};
    use serde_json::json;

    fn setup() -> (tempfile::TempDir, CoreState) {
        let root = tempfile::tempdir().unwrap();
        let prompts = root.path().join("prompts");
        std::fs::create_dir(&prompts).unwrap();
        std::fs::write(prompts.join("通用优化.txt"), "原模板 {text}").unwrap();
        std::fs::write(prompts.join("会议记录.txt"), "会议").unwrap();
        let mut core = CoreState::init(&root.path().join("data"), Platform::Windows).unwrap();
        core.prompts_dir = prompts;
        (root, core)
    }

    #[test]
    fn 旧预设保留原文与引用且助手模板不参与录音() {
        let (_root, core) = setup();
        let old: UserSettings = serde_json::from_value(json!({"default_preset_id":"preset-通用优化"})).unwrap();
        assert!(old.skills.is_empty());
        let skills = with_settings(core.prompt_library().load_all(), &old);
        assert_eq!(skills.len(), 7);
        for id in ["translate", "summary", "format", "markdown", "notes"] {
            let skill = skills.iter().find(|s| s.id == id).unwrap();
            assert!(skill.enabled && skill.is_builtin && !skill.is_preset && skill.model_id.is_none());
            assert!(core.prompt_library().find(id).is_none());
        }
        let preset = skills.iter().find(|s| s.id == "preset-通用优化").unwrap();
        assert_eq!(preset.prompt, "原模板 {text}");
        assert!(preset.is_preset);
    }

    #[test]
    fn 配置按字段合并并支持重置和排序() {
        let (_root, core) = setup();
        core.apply_settings_update(&json!({"skills": {
            "notes":{"order": -1}, "summary":{"favorite":true, "model_id":"m", "keywords":[]}
        }}))
        .unwrap();
        core.apply_settings_update(
            &json!({"skills":{"summary":{"inputs":["record"], "agent":false, "output":"insert"}}}),
        )
        .unwrap();
        let list = catalog(&core);
        assert_eq!(list[0].id, "summary");
        assert_eq!(list[1].id, "notes");
        assert!(list[0].keywords.is_empty() && !list[0].agent);
        assert_eq!(list[0].model_id.as_deref(), Some("m"));
        assert_eq!(list[0].inputs, ["record"]);
        assert_eq!(list[0].output, "insert");
        let stored = UserSettings::load(&core.settings_path, core.platform);
        assert_eq!(serde_json::to_value(&stored.skills["notes"]).unwrap(), json!({"order":-1}));
        for invalid in [json!({"inputs":[]}), json!({"inputs":["bad"]}), json!({"output":"bad"})] {
            assert!(core.apply_settings_update(&json!({"skills":{"notes":invalid}})).is_err());
        }
        core.apply_settings_update(&json!({"skills":{"notes":null, "summary":{"model_id":null}}})).unwrap();
        assert_eq!(core.settings().skills.len(), 1);
        assert!(catalog(&core)[0].model_id.is_none());
    }

    #[test]
    fn 关键词和入口按技能校验() {
        let (_dir, core) = setup();
        core.apply_settings_update(&json!({"skills":{"summary":{"keywords":["read","READ"],"icon":"摘"}}})).unwrap();
        assert!(core.apply_settings_update(&json!({"skills":{"format":{"keywords":["Read"]}}})).is_err());
        assert!(core.apply_settings_update(&json!({"skills":{"format":{"icon":"排版"}}})).is_err());
        assert!(core.apply_settings_update(&json!({"skills":{"preset-通用优化":{"inputs":["session"]}}})).is_err());
        core.apply_settings_update(&json!({"skills":{"preset-会议记录":{"inputs":["selection"]}}})).unwrap();
        assert!(core.select_default_preset("preset-会议记录").unwrap().is_none());
        let summary = catalog(&core).into_iter().find(|s| s.id == "summary").unwrap();
        assert_eq!(summary.keywords, ["read"]);
        assert_eq!(summary.icon, "摘");
    }

    #[test]
    fn 引用中的预设不可禁用且轮换跳过禁用项() {
        let (_root, core) = setup();
        assert!(core.apply_settings_update(&json!({"skills":{"preset-通用优化":{"enabled":false}}})).is_err());
        core.apply_settings_update(&json!({"rewrite_preset_id":"preset-会议记录"})).unwrap();
        let disable = json!({"skills":{"preset-会议记录":{"enabled":false}}});
        assert!(core.apply_settings_update(&disable).is_err());
        core.apply_settings_update(&json!({"rewrite_preset_id":""})).unwrap();
        core.apply_settings_update(&disable).unwrap();
        assert!(core.select_default_preset("preset-会议记录").unwrap().is_none());
        assert_eq!(core.cycle_default_preset().unwrap().unwrap().id, "preset-通用优化");
        assert!(catalog(&core).iter().any(|s| s.id == "preset-会议记录" && !s.enabled));
    }

    #[test]
    fn 翻译与划词共用模型和语言设置() {
        let (_root, core) = setup();
        core.apply_settings_update(&json!({"translate_target_lang":"ja","translate_model_id":"original"})).unwrap();
        let translation = &catalog(&core)[0];
        assert_eq!(translation.model_id.as_deref(), Some("original"));
        assert!(translation.prompt.contains("日语") && translation.prompt.contains("解读"));
        core.apply_settings_update(&json!({"skills":{"translate":{"model_id":"changed"}}})).unwrap();
        assert_eq!(core.settings().translate_model_id.as_deref(), Some("changed"));
        assert!(core.settings().skills.is_empty());
        core.apply_settings_update(&json!({"translate_mode":"quick","translate_model_id":""})).unwrap();
        let translation = &catalog(&core)[0];
        assert!(translation.model_id.is_none() && !translation.prompt.contains("解读"));
    }

    #[test]
    fn 自定义改名不丢配置且删除清理配置() {
        let (_root, core) = setup();
        let lib = core.prompt_library();
        let item =
            lib.create(&PresetDraft { name: Some("周报".into()), prompt_template: Some("原文".into()) }).unwrap();
        core.apply_settings_update(&json!({"skills":{&item.id:{"description":"描述"}}})).unwrap();
        lib.update(&item.id, &PresetDraft { name: Some("日报".into()), ..Default::default() }).unwrap();
        let skill = catalog(&core).into_iter().find(|s| s.id == item.id).unwrap();
        assert!(skill.is_preset && !skill.is_builtin && !skill.agent);
        assert_eq!(skill.name, "日报");
        assert_eq!(skill.description, "描述");
        assert_eq!(skill.prompt, "原文");
        core.delete_custom_preset(&item.id).unwrap();
        assert!(core.settings().skills.is_empty());
    }
}

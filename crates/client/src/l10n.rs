//! 本地化：中文语言包 + CJK 字体加载。
//!
//! # 设计
//!
//! - **字体**：启动时按候选路径尝试加载 CJK 字体（可放 `assets/fonts/*.ttf`，
//!   或退到 macOS 自带 `Arial Unicode.ttf`）。加载失败 → 自动回落英文，**不显示豆腐块**。
//! - **文案**：条目名/单位名由规则表**能力字段**派生（不依赖 id 顺序），UI 标签集中在此处。
//! - **渲染**：所有文字走 [`text`]，未注入字体时等价于 `draw_text`（ASCII 内置字体）。

use macroquad::prelude::*;

use engine::ruleset::{ItemCategory, ItemDef};

/// 语言：`zh` = 有 CJK 字体；否则英文（防豆腐块）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub fn pick(cjk_loaded: bool) -> Lang {
        if cjk_loaded {
            Lang::Zh
        } else {
            Lang::En
        }
    }
    pub fn zh(self) -> bool {
        matches!(self, Lang::Zh)
    }
}

/// 尝试加载 CJK 字体（顺序即优先级）。
pub async fn load_cjk_font() -> Option<Font> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(p) = std::env::var("GAME_CJK_FONT") {
        candidates.push(p);
    }
    // 仓库内字体（若用户放了 OFL 字体，优先用）
    for name in ["assets/fonts/NotoSansSC-Regular.ttf", "assets/fonts/SourceHanSansCN-Regular.ttf"] {
        candidates.push(name.to_string());
    }
    // macOS 自带（本地运行可用；发行时请换 OFL 字体）
    candidates.push("/System/Library/Fonts/Supplemental/Arial Unicode.ttf".into());
    candidates.push("/System/Library/Fonts/Supplemental/Songti.ttc".into());
    candidates.push("/System/Library/Fonts/PingFang.ttc".into());

    for path in candidates {
        if let Ok(f) = load_ttf_font(&path).await {
            return Some(f);
        }
    }
    None
}

/// 统一文字绘制（带 CJK 字体时用 `draw_text_ex`）。
pub fn text(font: Option<&Font>, s: &str, x: f32, y: f32, size: f32, color: Color) {
    match font {
        Some(f) => {
            draw_text_ex(
                s,
                x,
                y,
                TextParams {
                    font: Some(f),
                    font_size: size as u16,
                    color,
                    ..Default::default()
                },
            );
        }
        None => {
            draw_text(s, x, y, size, color);
        }
    }
}

/// 文字宽度（用于右对齐/居中）。
pub fn measure(font: Option<&Font>, s: &str, size: f32) -> TextDimensions {
    match font {
        Some(f) => measure_text(s, Some(f), size as u16, 1.0),
        None => measure_text(s, None, size as u16, 1.0),
    }
}

// ---- 条目名（由能力字段派生，不依赖 id）--------------------------------

/// 完整名（面板/提示用）。
pub fn item_name(lang: Lang, def: &ItemDef) -> &'static str {
    let zh = lang.zh();
    if def.can_deploy && def.produces_conyard {
        if zh { "基地车" } else { "MCV" }
    } else if def.is_conyard {
        if zh { "建造厂" } else { "ConYard" }
    } else if def.is_refinery {
        if zh { "精炼厂" } else { "Refinery" }
    } else if def.mine_ore.is_some() {
        if zh { "采矿车" } else { "Miner" }
    } else if def.produces == Some(ItemCategory::Infantry) {
        if zh { "兵营" } else { "Barracks" }
    } else if def.produces == Some(ItemCategory::Vehicle) {
        if zh { "战车工厂" } else { "War Factory" }
    } else if def.power > 0 {
        if zh { "电厂" } else { "Power Plant" }
    } else if def.category == ItemCategory::Infantry {
        if zh { "步兵" } else { "Infantry" }
    } else if def.category == ItemCategory::Vehicle {
        if zh { "坦克" } else { "Tank" }
    } else {
        if zh { "建筑" } else { "Structure" }
    }
}

/// 地图上的短标签（2 字以内；中文 1–2 字更易读）。
pub fn item_short(lang: Lang, def: &ItemDef) -> &'static str {
    let zh = lang.zh();
    if def.can_deploy && def.produces_conyard {
        if zh { "基地" } else { "MCV" }
    } else if def.is_conyard {
        if zh { "建造" } else { "CY" }
    } else if def.is_refinery {
        if zh { "精炼" } else { "REF" }
    } else if def.mine_ore.is_some() {
        if zh { "矿车" } else { "MIN" }
    } else if def.produces == Some(ItemCategory::Infantry) {
        if zh { "兵营" } else { "BRK" }
    } else if def.produces == Some(ItemCategory::Vehicle) {
        if zh { "车厂" } else { "FAC" }
    } else if def.power > 0 {
        if zh { "电厂" } else { "PWR" }
    } else if def.category == ItemCategory::Infantry {
        if zh { "步兵" } else { "INF" }
    } else if def.category == ItemCategory::Vehicle {
        if zh { "坦克" } else { "VEH" }
    } else {
        if zh { "建筑" } else { "BLD" }
    }
}



/// 单条 UI 文案（键 → 当前语言）。
pub fn ui(lang: Lang, key: &str) -> &'static str {
    let zh = lang.zh();
    match (key, zh) {
        ("build", true) => "建造",
        ("build", false) => "BUILD",
        ("def", true) => "防御",
        ("def", false) => "DEF",
        ("unit", true) => "单位",
        ("unit", false) => "UNIT",
        ("power", true) => "电力",
        ("power", false) => "POWER",
        ("credits", true) => "资金",
        ("credits", false) => "CREDITS",
        ("hp", true) => "生命",
        ("hp", false) => "HP",
        ("ready", true) => "就绪",
        ("ready", false) => "READY",
        ("production", true) => "生产",
        ("production", false) => "PRODUCTION",
        ("place", true) => "待放置",
        ("place", false) => "PLACE",
        ("structure", true) => "建筑",
        ("structure", false) => "STRUCTURE",
        ("unit_one", true) => "单位",
        ("unit_one", false) => "UNIT",
        ("more", true) => "更多",
        ("more", false) => "MORE",
        ("spectator", true) => "旁观（只读）：指令输入已禁用",
        ("spectator", false) => "SPECTATOR (read-only): command input disabled",
        ("build_hint", true) => "点击图标建造 / 训练",
        ("build_hint", false) => "[B] BUILD MENU (click item)",
        ("menu_hint", true) => "点击条目建造 / 训练",
        ("menu_hint", false) => "BUILD MENU: click an item",
        ("cancelled", true) => "已取消放置",
        ("cancelled", false) => "placement cancelled",
        // ---- 本地 AI（启动器配置 / 对局内面板）----
        ("my_seat", true) => "我的席位",
        ("my_seat", false) => "MY SEAT",
        ("me", true) => "我自己",
        ("me", false) => "MYSELF",
        ("local_ai", true) => "本地 AI",
        ("local_ai", false) => "LOCAL AI",
        ("configure", true) => "配置…",
        ("configure", false) => "CONFIG…",
        ("ai_profiles", true) => "档案",
        ("ai_profiles", false) => "PROFILE",
        ("name", true) => "名称",
        ("name", false) => "NAME",
        ("base_url", true) => "地址",
        ("base_url", false) => "BASE URL",
        ("model", true) => "模型",
        ("model", false) => "MODEL",
        ("api_key", true) => "密钥",
        ("api_key", false) => "API KEY",
        ("remember_key", true) => "记住密钥（勾选后需填名称，保存进列表）",
        ("remember_key", false) => "REMEMBER KEY (needs a name to save)",
        ("cadence", true) => "节奏",
        ("cadence", false) => "CADENCE",
        ("check", true) => "检测",
        ("check", false) => "TEST",
        ("checking", true) => "检测中…",
        ("checking", false) => "TESTING…",
        ("not_checked", true) => "未检测",
        ("not_checked", false) => "NOT TESTED",
        ("not_configured", true) => "未配置",
        ("not_configured", false) => "NOT CONFIGURED",
        ("ready_badge", true) => "已就绪",
        ("ready_badge", false) => "READY",
        ("check_failed", true) => "检测失败",
        ("check_failed", false) => "TEST FAILED",
        ("save", true) => "保存",
        ("save", false) => "SAVE",
        ("delete", true) => "删除",
        ("delete", false) => "DELETE",
        ("ai_hint", true) => "检测通过后才能开局；未检测时点「开始游戏」会自动检测一次。",
        ("ai_hint", false) => "A passing test is required; START auto-tests if needed.",
        ("unsaved", true) => "有未保存的改动：再按一次 Esc 丢弃",
        ("unsaved", false) => "UNSAVED CHANGES: press Esc again to discard",
        ("need_fields", true) => "请填写地址与模型",
        ("need_fields", false) => "FILL IN URL AND MODEL",
        ("need_check", true) => "请先检测",
        ("need_check", false) => "TEST FIRST",
        ("ai_panel", true) => "本地 AI 决策",
        ("ai_panel", false) => "LOCAL AI",
        ("ai_dead", true) => "AI 已掉线",
        ("ai_dead", false) => "AI DISCONNECTED",
        ("style", true) => "代打风格",
        ("style", false) => "STYLE",
        ("full_mode", true) => "全权",
        ("full_mode", false) => "FULL",
        ("hybrid_mode", true) => "指挥",
        ("hybrid_mode", false) => "COMMANDER",
        ("new_profile", true) => "新建",
        ("new_profile", false) => "NEW",
        ("paste", true) => "粘贴",
        ("paste", false) => "PASTE",
        ("paste_first", true) => "先点一个输入框，再点「粘贴」",
        ("paste_first", false) => "click a field, then PASTE",
        ("ai_panel_latest", true) => "● 最新",
        ("ai_panel_latest", false) => "● LIVE",
        ("ai_panel_hist", true) => "↑ 历史（滚到底=最新）",
        ("ai_panel_hist", false) => "↑ HISTORY (bottom = live)",
        ("ai_panel_empty", true) => "（等待模型第一轮决策…）",
        ("ai_panel_empty", false) => "(waiting for the first decision…)",
        ("ai_panel_scroll_hint", true) => "滚轮滚动 · PgUp/PgDn 翻页",
        ("ai_panel_scroll_hint", false) => "wheel to scroll · PgUp/PgDn",
        _ => "",
    }
}

/// 常见状态串翻译（`input.rs` 里写的是英文；这里做映射，未知原样返回）。
pub fn translate_status(lang: Lang, s: &str) -> String {
    if !lang.zh() || s.is_empty() {
        return s.to_string();
    }
    let t = if s.starts_with("BUILD MENU") {
        "建造菜单：点击条目".to_string()
    } else if s == "placement cancelled" {
        "已取消放置".to_string()
    } else if s.starts_with("place it") || s.starts_with("place ") {
        s.replace("place ", "放置 ")
    } else if s.starts_with("build item") {
        s.replace("build item", "建造")
    } else if s.starts_with("train item") {
        s.replace("train item", "训练")
    } else if s.contains("SPECTATOR") {
        ui(lang, "spectator").to_string()
    } else if s.starts_with("selected") {
        s.replace("selected", "已选")
    } else {
        return s.to_string();
    };
    t
}





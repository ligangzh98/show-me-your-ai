//! 开局菜单（启动器）：选地图 / 对手 / 种子 / 初始速度 → 拉起宿主与 AI → 连上开局。
//!
//! # 语义契约
//!
//! - 菜单**不含任何模拟逻辑**：它只拼一条启动命令行（`tcp_host` + 对手 Bot），
//!   开局后一切仍由宿主里的权威引擎决定。
//! - 所有可配置项都会落进子进程参数（终端里能原样复现同一局），菜单不发明规则。
//! - 退出菜单（Esc / 关闭窗口）= 不启动任何子进程。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use macroquad::prelude::*;

use crate::art;
use crate::l10n::{self, Lang};
use crate::llm::{validate_name, CheckState, LlmProfile};

const PANEL: u32 = 0x14181c;
const PANEL_DARK: u32 = 0x0c0e10;
const EDGE: u32 = 0x46505c;
const TEXT: u32 = 0xc8d2dc;
const DIM: u32 = 0x8a97a6;
const ACCENT: u32 = 0xd8b23a;
const GREEN: u32 = 0x5ac86e;

/// 对手类型（与 `scripts/` 里的启动命令一一对应）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Opponent {
    /// 官方 AI（`bots/official`，默认）。
    OfficialAi,
    /// 第三方 Python 示例（`bots/examples/python_miner`，跨语言演示）。
    PythonDemo,
}

impl Opponent {
    fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Opponent::OfficialAi, true) => "官方 AI",
            (Opponent::OfficialAi, false) => "OFFICIAL AI",
            (Opponent::PythonDemo, true) => "Python 示例",
            (Opponent::PythonDemo, false) => "PYTHON DEMO",
        }
    }

    fn cycle(self) -> Self {
        match self {
            Opponent::OfficialAi => Opponent::PythonDemo,
            Opponent::PythonDemo => Opponent::OfficialAi,
        }
    }
}

/// 官方 AI 难度（仅对 [`Opponent::OfficialAi`] 生效）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AiLevel {
    Weak,
    Medium,
    Master,
}

impl AiLevel {
    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (AiLevel::Weak, true) => "弱",
            (AiLevel::Weak, false) => "WEAK",
            (AiLevel::Medium, true) => "中",
            (AiLevel::Medium, false) => "MEDIUM",
            (AiLevel::Master, true) => "大师",
            (AiLevel::Master, false) => "MASTER",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            AiLevel::Weak => AiLevel::Medium,
            AiLevel::Medium => AiLevel::Master,
            AiLevel::Master => AiLevel::Weak,
        }
    }

    pub fn cli(self) -> &'static str {
        match self {
            AiLevel::Weak => "weak",
            AiLevel::Medium => "medium",
            AiLevel::Master => "master",
        }
    }
}

/// 我的席位由谁操作（设计 §5.1）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MySeat {
    /// 我自己玩（客户端坐席位 1 当玩家）。
    Human,
    /// 本地 AI 代打（客户端改为旁观，Bot 坐席位 1）。
    LocalAi,
}

impl MySeat {
    pub fn toggle(self) -> Self {
        match self {
            MySeat::Human => MySeat::LocalAi,
            MySeat::LocalAi => MySeat::Human,
        }
    }

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (MySeat::Human, true) => "我自己",
            (MySeat::Human, false) => "MYSELF",
            (MySeat::LocalAi, true) => "本地 AI",
            (MySeat::LocalAi, false) => "LOCAL AI",
        }
    }
}

/// 本地 AI 本局参数（档案是持久化的，这里是本次开局用到的快照）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmLaunch {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub cadence_secs: u64,
    pub profile_name: Option<String>,
}

/// 配置表单字段（焦点 / 编辑寻址）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Name,
    BaseUrl,
    Model,
    ApiKey,
}

/// 配置模态里的表单内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiForm {
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub remember_key: bool,
    pub cadence_secs: u64,
}

impl Default for AiForm {
    fn default() -> Self {
        AiForm {
            name: String::new(),
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            remember_key: true,
            cadence_secs: 3,
        }
    }
}

impl AiForm {
    /// 全新档案的默认值（地址预填 Ollama 本地默认，省一次输入）。
    pub fn new_profile() -> Self {
        AiForm { base_url: "http://127.0.0.1:11434/v1".to_string(), ..Default::default() }
    }
}

/// 点「开始游戏」被拦下的原因（文案在界面层按语言映射）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockReason {
    NeedFields,
    NeedCheck,
    Checking,
    CheckFailed,
}

fn field_slot(f: &mut AiForm, fld: Field) -> &mut String {
    match fld {
        Field::Name => &mut f.name,
        Field::BaseUrl => &mut f.base_url,
        Field::Model => &mut f.model,
        Field::ApiKey => &mut f.api_key,
    }
}

/// 读字段文本。
pub fn field_text(f: &AiForm, fld: Field) -> &str {
    match fld {
        Field::Name => &f.name,
        Field::BaseUrl => &f.base_url,
        Field::Model => &f.model,
        Field::ApiKey => &f.api_key,
    }
}

/// 字段长度上限（按字符计）。
pub fn field_limit(fld: Field) -> usize {
    if fld == Field::Name {
        24
    } else {
        200
    }
}

/// 键入一个字符（控制字符丢弃；到上限即停）。
pub fn apply_char(f: &mut AiForm, fld: Field, ch: char) {
    if ch.is_control() {
        return;
    }
    let limit = field_limit(fld);
    let s = field_slot(f, fld);
    if s.chars().count() < limit {
        s.push(ch);
    }
}

/// 退格一个字符（UTF-8 安全）。
pub fn backspace(f: &mut AiForm, fld: Field) {
    field_slot(f, fld).pop();
}

/// 粘贴：清洗控制字符后追加，超上限截断（**不写换行进配置**）。
pub fn paste(f: &mut AiForm, fld: Field, text: &str) {
    let limit = field_limit(fld);
    let s = field_slot(f, fld);
    for ch in text.chars().filter(|c| !c.is_control()) {
        if s.chars().count() >= limit {
            break;
        }
        s.push(ch);
    }
}

/// 档案 → 表单。
pub fn form_from_profile(p: &LlmProfile) -> AiForm {
    AiForm {
        name: p.name.clone(),
        base_url: p.base_url.clone(),
        model: p.model.clone(),
        api_key: p.api_key.clone(),
        remember_key: true,
        cadence_secs: p.cadence_secs,
    }
}

/// 表单 → 档案（只有勾了「记住密钥」才允许保存）。
pub fn profile_from_form(f: &AiForm) -> Result<LlmProfile, String> {
    if !f.remember_key {
        return Err("未勾选「记住密钥」：本局临时使用，不保存".to_string());
    }
    let name = validate_name(&f.name)?;
    let base_url = f.base_url.trim();
    let model = f.model.trim();
    if base_url.is_empty() {
        return Err("地址不能为空".to_string());
    }
    if model.is_empty() {
        return Err("模型名不能为空".to_string());
    }
    Ok(LlmProfile {
        name,
        base_url: base_url.to_string(),
        model: model.to_string(),
        api_key: f.api_key.clone(),
        remember_key: true,
        cadence_secs: f.cadence_secs.max(1),
    })
}

/// 开局闸门：`None` = 可以开局；否则是被拦下的原因。
pub fn start_blocked_reason(seat: MySeat, form: &AiForm, check: &CheckState) -> Option<BlockReason> {
    if seat == MySeat::Human {
        return None;
    }
    if form.base_url.trim().is_empty() || form.model.trim().is_empty() {
        return Some(BlockReason::NeedFields);
    }
    match check {
        CheckState::Ready { .. } => None,
        CheckState::Checking => Some(BlockReason::Checking),
        CheckState::NotConfigured | CheckState::Unchecked => Some(BlockReason::NeedCheck),
        CheckState::Failed { .. } => Some(BlockReason::CheckFailed),
    }
}

/// 菜单产出的开局参数（全部会变成子进程命令行参数）。
pub struct Launch {
    pub map: PathBuf,
    pub seed: u64,
    pub speed_permille: u64,
    pub opponent: Opponent,
    pub ai_level: AiLevel,
    pub port: u16,
    pub log_path: PathBuf,
    /// 我的席位：我自己 / 本地 AI 代打。
    pub my_seat: MySeat,
    /// 本地 AI 模式的本局参数（`None` = 我自己玩）。
    pub llm: Option<LlmLaunch>,
}

fn hit(r: (f32, f32, f32, f32), x: f32, y: f32) -> bool {
    x >= r.0 && x <= r.0 + r.2 && y >= r.1 && y <= r.1 + r.3
}

fn panel(x: f32, y: f32, w: f32, h: f32, fill: u32) {
    draw_rectangle(x, y, w, h, art::c(fill));
    draw_rectangle_lines(x, y, w, h, 1.0, art::c(EDGE));
}

/// 画一个按钮并返回「本帧是否被点击」。
#[allow(clippy::too_many_arguments)]
fn button(
    font: Option<&Font>,
    r: (f32, f32, f32, f32),
    text: &str,
    active: bool,
    size: f32,
    mx: f32,
    my: f32,
    pressed: bool,
) -> bool {
    let hover = hit(r, mx, my);
    let fill = if active {
        0x33403a
    } else if hover {
        0x222a31
    } else {
        0x1b2126
    };
    draw_rectangle(r.0, r.1, r.2, r.3, art::c(fill));
    draw_rectangle_lines(
        r.0,
        r.1,
        r.2,
        r.3,
        if active { 2.0 } else { 1.0 },
        art::c(if active {
            GREEN
        } else if hover {
            ACCENT
        } else {
            EDGE
        }),
    );
    let dim = l10n::measure(font, text, size);
    l10n::text(
        font,
        text,
        r.0 + (r.2 - dim.width) / 2.0,
        r.1 + r.3 / 2.0 + size * 0.34,
        size,
        art::c(if active { 0x8ae09a } else { TEXT }),
    );
    hover && pressed
}

fn scan_maps() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("data/maps") {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("toml") {
                out.push(p);
            }
        }
    }
    out.sort();
    let mut out = visible_maps(out);
    if out.is_empty() {
        out.push(PathBuf::from("data/maps/duel_64.toml"));
    }
    out
}

/// 可选地图列表：隐藏随机图落盘文件（`gen_*`，只供本局与回放使用）。
fn visible_maps(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| {
            !p.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .starts_with("gen_")
        })
        .collect()
}

/// 随机图文件名（含 seed，便于与同 seed 的对局日志配对）。
fn gen_map_filename(unix_secs: u64, seed: u64) -> String {
    format!("gen_{unix_secs}-seed{seed}.toml")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 开局时生成随机图并落盘到 `data/maps/`（`load_data` 靠该目录向上找 `factions/`）。
fn make_random_map(seed: u64) -> Result<PathBuf, String> {
    let (_, rules) = engine::load_data(std::path::Path::new("data/maps/duel_64.toml"))
        .map_err(|e| format!("装载规则失败: {e}"))?;
    let map = engine::mapgen::generate(
        &engine::mapgen::MapGenParams { seed, ..Default::default() },
        &rules,
    )
    .map_err(|e| format!("生成地图失败（请换一个种子重试）: {e}"))?;
    let path = PathBuf::from("data/maps").join(gen_map_filename(now_secs(), seed));
    std::fs::write(&path, map.to_toml(&format!("gen-seed{seed}")))
        .map_err(|e| format!("写地图失败: {e}"))?;
    Ok(path)
}

fn pick_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(9116)
}

fn random_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    // 与进程号混一下，避免同一纳秒内的两次点击同种子；收敛到 1..=999999。
    (nanos ^ ((std::process::id() as u64) << 17)) % 999_999 + 1
}

fn speed_label(permille: u64) -> String {
    if permille % 1000 == 0 {
        format!("{}×", permille / 1000)
    } else {
        format!("{:.1}×", permille as f64 / 1000.0)
    }
}

/// 开局日志路径：`out/matches/<unix 秒>-seed<seed>.ndjson`。
fn log_path_for(seed: u64) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    PathBuf::from(format!("out/matches/{secs}-seed{seed}.ndjson"))
}

/// 默认开局参数（`--quick` 跳过菜单时用）：第一张地图 / 官方 AI / 随机种子 / 1×。
pub fn default_launch() -> Launch {
    // 默认用更大的 field_96（96×96）；没有它才退回第一张图。
    let maps = scan_maps();
    let map = maps
        .iter()
        .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some("field_96"))
        .cloned()
        .or_else(|| maps.into_iter().next())
        .unwrap_or_else(|| PathBuf::from("data/maps/duel_64.toml"));
    let seed = random_seed();
    Launch {
        map,
        seed,
        speed_permille: 1000,
        opponent: Opponent::OfficialAi,
        ai_level: AiLevel::Weak,
        port: pick_port(),
        log_path: log_path_for(seed),
        my_seat: MySeat::Human,
        llm: None,
    }
}

/// 跑菜单直到用户点「开始游戏」（返回开局参数）或退出（返回 `None`）。
/// `error` = 上一次启动失败的提示（返回菜单继续改配置）。
pub async fn run(font: Option<&Font>, lang: Lang, error: Option<String>) -> Option<Launch> {
    let zh = lang.zh();
    let maps = scan_maps();
    // 菜单默认停在 field_96（大图）；没有就第一张。
    let mut map_idx: usize = maps
        .iter()
        .position(|p| p.file_stem().and_then(|s| s.to_str()) == Some("field_96"))
        .unwrap_or(0);
    let mut opponent = Opponent::OfficialAi;
    let mut ai_level = AiLevel::Weak;
    let mut my_seat = MySeat::Human;
    let mut llm: Option<LlmLaunch> = None;
    let mut seed = random_seed();
    let mut speed_idx: usize = 1; // 1×
    let port = pick_port();

    let mut status = error;
    loop {
        // 菜单用系统光标（游戏内才隐藏并自绘）。
        show_mouse(true);
        let (mx, my) = mouse_position();
        let pressed = is_mouse_button_pressed(MouseButton::Left);
        let (sw, sh) = (screen_width(), screen_height());

        clear_background(art::c(0x0b0d10));
        // 背景细网格（RA2 菜单的像素底纹感）
        let mut gx = 0.0;
        while gx < sw {
            draw_line(gx, 0.0, gx, sh, 1.0, art::c(0x10141a));
            gx += 32.0;
        }
        let mut gy = 0.0;
        while gy < sh {
            draw_line(0.0, gy, sw, gy, 1.0, art::c(0x0e1218));
            gy += 32.0;
        }

        // 标题
        let title = if zh { "红色警戒风格 · 单机 RTS" } else { "RA2-LIKE · SINGLE PLAYER RTS" };
        let tw = l10n::measure(font, title, 30.0);
        l10n::text(font, title, (sw - tw.width) / 2.0, 62.0, 30.0, art::c(ACCENT));
        let sub = if zh {
            "确定性引擎 · 外挂 AI · 等轴渲染 —— 选好配置，一键开局"
        } else {
            "deterministic engine · external AI · isometric renderer"
        };
        let swd = l10n::measure(font, sub, 15.0);
        l10n::text(font, sub, (sw - swd.width) / 2.0, 88.0, 15.0, art::c(DIM));

        // 面板
        let (px, py, pw, ph) = (290.0, 116.0, 700.0, 470.0);
        panel(px, py, pw, ph, PANEL);
        let lx = px + 28.0;
        let cx = px + 176.0;
        let rowh = 54.0;
        let mut ry = py + 26.0;

        // ① 地图（内置图 + 末尾「随机地图」伪项）
        l10n::text(font, if zh { "地图" } else { "MAP" }, lx, ry + 24.0, 15.0, art::c(TEXT));
        let total = maps.len() + 1;
        let map_name = if map_idx == maps.len() {
            if zh { "随机地图（按种子生成）" } else { "RANDOM MAP (BY SEED)" }.to_string()
        } else {
            maps[map_idx]
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string()
        };
        if button(font, (cx, ry + 2.0, 34.0, 30.0), "<", false, 15.0, mx, my, pressed) {
            map_idx = (map_idx + total - 1) % total;
        }
        let box_r = (cx + 42.0, ry + 2.0, 300.0, 30.0);
        panel(box_r.0, box_r.1, box_r.2, box_r.3, PANEL_DARK);
        let mw = l10n::measure(font, &map_name, 15.0);
        l10n::text(font, &map_name, box_r.0 + (box_r.2 - mw.width) / 2.0, box_r.1 + 21.0, 15.0, art::c(TEXT));
        if button(font, (cx + 350.0, ry + 2.0, 34.0, 30.0), ">", false, 15.0, mx, my, pressed) {
            map_idx = (map_idx + 1) % total;
        }
        ry += rowh;

        // ② 对手
        l10n::text(font, if zh { "对手" } else { "OPPONENT" }, lx, ry + 24.0, 15.0, art::c(TEXT));
        if button(font, (cx, ry + 2.0, 160.0, 30.0), opponent.label(zh), true, 15.0, mx, my, pressed) {
            opponent = opponent.cycle();
        }
        let level_on = opponent == Opponent::OfficialAi;
        let level_txt = if level_on {
            if zh {
                format!("等级 {}", ai_level.label(zh))
            } else {
                format!("LEVEL {}", ai_level.label(zh))
            }
        } else {
            if zh { "等级 —" } else { "LEVEL —" }.to_string()
        };
        if button(
            font,
            (cx + 168.0, ry + 2.0, 140.0, 30.0),
            &level_txt,
            level_on,
            14.0,
            mx,
            my,
            pressed,
        ) && level_on
        {
            ai_level = ai_level.cycle();
        }
        let hint = if level_on {
            if zh { "点一下切换" } else { "click to switch" }
        } else if zh {
            "仅官方 AI"
        } else {
            "official AI only"
        };
        l10n::text(font, hint, cx + 318.0, ry + 23.0, 12.5, art::c(DIM));
        ry += rowh;

        // ③ 种子
        l10n::text(font, if zh { "种子" } else { "SEED" }, lx, ry + 24.0, 15.0, art::c(TEXT));
        if button(font, (cx, ry + 2.0, 52.0, 30.0), "-100", false, 13.0, mx, my, pressed) {
            seed = seed.saturating_sub(100);
        }
        if button(font, (cx + 58.0, ry + 2.0, 40.0, 30.0), "-1", false, 13.0, mx, my, pressed) {
            seed = seed.saturating_sub(1);
        }
        let seed_r = (cx + 104.0, ry + 2.0, 150.0, 30.0);
        panel(seed_r.0, seed_r.1, seed_r.2, seed_r.3, PANEL_DARK);
        let seed_txt = format!("{seed}");
        let sw2 = l10n::measure(font, &seed_txt, 15.0);
        l10n::text(
            font,
            &seed_txt,
            seed_r.0 + (seed_r.2 - sw2.width) / 2.0,
            seed_r.1 + 21.0,
            15.0,
            art::c(TEXT),
        );
        if button(font, (cx + 260.0, ry + 2.0, 40.0, 30.0), "+1", false, 13.0, mx, my, pressed) {
            seed = seed.saturating_add(1);
        }
        if button(font, (cx + 306.0, ry + 2.0, 52.0, 30.0), "+100", false, 13.0, mx, my, pressed) {
            seed = seed.saturating_add(100);
        }
        if button(font, (cx + 364.0, ry + 2.0, 60.0, 30.0), if zh { "随机" } else { "RAND" }, false, 13.0, mx, my, pressed) {
            seed = random_seed();
        }
        ry += rowh;

        // ④ 初始速度
        l10n::text(font, if zh { "初始速度" } else { "SPEED" }, lx, ry + 24.0, 15.0, art::c(TEXT));
        for (i, permille) in crate::ui::SPEED_STEPS.iter().enumerate() {
            let bx = cx + i as f32 * 74.0;
            if button(
                font,
                (bx, ry + 2.0, 68.0, 30.0),
                &speed_label(*permille),
                i == speed_idx,
                14.0,
                mx,
                my,
                pressed,
            ) {
                speed_idx = i;
            }
        }
        l10n::text(
            font,
            if zh { "开局后可随时按 F2 改" } else { "F2 in game" },
            cx + 382.0,
            ry + 23.0,
            12.5,
            art::c(DIM),
        );
        ry += rowh;

        // ⑤ 端口 / 日志（自动，免冲突）
        l10n::text(font, if zh { "端口" } else { "PORT" }, lx, ry + 24.0, 15.0, art::c(TEXT));
        l10n::text(
            font,
            &format!("127.0.0.1:{port}（{}）", if zh { "自动" } else { "auto" }),
            cx,
            ry + 24.0,
            15.0,
            art::c(TEXT),
        );
        ry += 34.0;
        l10n::text(font, if zh { "日志" } else { "LOG" }, lx, ry + 24.0, 15.0, art::c(TEXT));
        l10n::text(
            font,
            "out/matches/<时间>-seed<种子>.ndjson",
            cx,
            ry + 24.0,
            13.0,
            art::c(DIM),
        );

        // 状态 / 错误
        let (msg, col) = match &status {
            Some(e) => (format!("启动失败：{e}"), art::c(0xe06a6a)),
            None => (
                if zh {
                    "默认规则：兵营/车厂出单位 · 先生产后放置 · 施工中的建造厂不能下单".to_string()
                } else {
                    "default rules: barracks/war factory spawn units · build then place".to_string()
                },
                art::c(DIM),
            ),
        };
        l10n::text(font, &msg, px + 28.0, py + ph - 108.0, 13.0, col);

        // 开始 / 退出
        let start_r = (px + 120.0, py + 388.0, 280.0, 54.0);
        let quit_r = (px + 420.0, py + 388.0, 160.0, 54.0);
        let start = button(
            font,
            start_r,
            if zh { "开始游戏" } else { "START" },
            true,
            22.0,
            mx,
            my,
            pressed,
        ) || is_key_pressed(KeyCode::Enter);
        if button(font, quit_r, if zh { "退出" } else { "QUIT" }, false, 18.0, mx, my, pressed)
            || is_key_pressed(KeyCode::Escape)
        {
            std::process::exit(0);
        }

        let hint = if zh {
            "Enter = 开始 · Esc = 退出 · 左键框选/点地 · 右键取消 · F2 设置"
        } else {
            "Enter = start · Esc = quit · drag = select · right click = cancel · F2 settings"
        };
        let hw = l10n::measure(font, hint, 13.0);
        l10n::text(font, hint, (sw - hw.width) / 2.0, sh - 28.0, 13.0, art::c(DIM));

        if start {
            // 先把「启动中」画出来，再阻塞去拉子进程（≈1–2s）。
            draw_rectangle(0.0, 0.0, sw, sh, Color::new(0.0, 0.0, 0.0, 0.62));
            let t = if zh { "正在启动宿主与 AI…" } else { "starting host & AI…" };
            let tw = l10n::measure(font, t, 22.0);
            l10n::text(font, t, (sw - tw.width) / 2.0, sh / 2.0, 22.0, art::c(TEXT));
            next_frame().await;

            // 选中「随机地图」时即时生成（<5ms），失败回菜单显示原因。
            let map = if map_idx < maps.len() {
                maps[map_idx].clone()
            } else {
                match make_random_map(seed) {
                    Ok(p) => p,
                    Err(e) => {
                        status = Some(e);
                        next_frame().await;
                        continue;
                    }
                }
            };
            return Some(Launch {
                map,
                seed,
                speed_permille: crate::ui::SPEED_STEPS[speed_idx],
                opponent,
                ai_level,
                port,
                log_path: log_path_for(seed),
                my_seat,
                llm,
            });
        }

        next_frame().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_maps_hides_generated_files() {
        let paths: Vec<PathBuf> = ["duel_64", "field_96", "gen_1-seed2"]
            .iter()
            .map(|n| PathBuf::from(format!("data/maps/{n}.toml")))
            .collect();
        let kept = visible_maps(paths);
        assert_eq!(kept.len(), 2);
        assert!(kept
            .iter()
            .all(|p| !p.file_stem().unwrap().to_str().unwrap().starts_with("gen_")));
    }

    #[test]
    fn generated_filename_carries_seed() {
        assert_eq!(gen_map_filename(1_700_000_000, 42), "gen_1700000000-seed42.toml");
    }

    // ---- 配置表单（Task 3）----------------------------------------------

    #[test]
    fn test_apply_char_and_backspace_are_char_safe() {
        let mut f = AiForm::default();
        apply_char(&mut f, Field::Name, 'a');
        apply_char(&mut f, Field::Name, '中');
        assert_eq!(f.name, "a中");
        backspace(&mut f, Field::Name);
        assert_eq!(f.name, "a");
        backspace(&mut f, Field::Name);
        assert_eq!(f.name, "");
        backspace(&mut f, Field::Name); // 空串上退格不 panic
        assert_eq!(f.name, "");
    }

    #[test]
    fn test_field_limit_truncates() {
        let mut f = AiForm::default();
        for _ in 0..30 {
            apply_char(&mut f, Field::Name, 'x');
        }
        assert_eq!(f.name.chars().count(), field_limit(Field::Name));
        assert_eq!(field_limit(Field::Name), 24);
        assert_eq!(field_limit(Field::BaseUrl), 200);
    }

    #[test]
    fn test_paste_strips_control_and_truncates() {
        let mut f = AiForm::default();
        paste(&mut f, Field::BaseUrl, "http://h/v1\n\t ");
        assert_eq!(f.base_url, "http://h/v1 ");
        assert!(!f.base_url.contains('\n'));

        let mut g = AiForm::default();
        paste(&mut g, Field::ApiKey, &"k".repeat(400));
        assert_eq!(g.api_key.chars().count(), 200);
    }

    #[test]
    fn test_start_blocked_reason_matrix() {
        let mut f = AiForm {
            base_url: "http://h/v1".into(),
            model: "m".into(),
            ..Default::default()
        };
        assert_eq!(
            start_blocked_reason(MySeat::Human, &f, &CheckState::NotConfigured),
            None
        );
        assert_eq!(
            start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Unchecked),
            Some(BlockReason::NeedCheck)
        );
        assert_eq!(
            start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Checking),
            Some(BlockReason::Checking)
        );
        assert_eq!(
            start_blocked_reason(
                MySeat::LocalAi,
                &f,
                &CheckState::Ready { model: "m".into(), latency_ms: 1 }
            ),
            None
        );
        assert_eq!(
            start_blocked_reason(
                MySeat::LocalAi,
                &f,
                &CheckState::Failed { error: "x".into(), hint: String::new() }
            ),
            Some(BlockReason::CheckFailed)
        );
        f.model.clear();
        assert_eq!(
            start_blocked_reason(MySeat::LocalAi, &f, &CheckState::Unchecked),
            Some(BlockReason::NeedFields)
        );
    }

    #[test]
    fn test_start_allowed_with_temp_config_when_save_fails() {
        // 未勾「记住密钥」的表单不进档案，但开局闸门只看表单与检测状态。
        let f = AiForm {
            base_url: "http://h/v1".into(),
            model: "m".into(),
            remember_key: false,
            ..Default::default()
        };
        let ready = CheckState::Ready { model: "m".into(), latency_ms: 5 };
        assert_eq!(start_blocked_reason(MySeat::LocalAi, &f, &ready), None);
        assert!(profile_from_form(&f).is_err(), "未勾记住时不该能落盘");
    }

    #[test]
    fn test_form_profile_round_trip() {
        let p = LlmProfile {
            name: "qwen".into(),
            base_url: "http://h/v1".into(),
            model: "m".into(),
            api_key: "k".into(),
            remember_key: true,
            cadence_secs: 5,
        };
        let f = form_from_profile(&p);
        assert_eq!(profile_from_form(&f).unwrap(), p);
    }
}

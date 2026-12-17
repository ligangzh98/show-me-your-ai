//! 开局菜单（启动器）：选地图 / 模式 / 对手 / 我的席位 / 初始速度 → 拉起宿主与 AI → 连上开局。
//! 种子不在界面展示：每次启动自动随机（仍写入日志文件名与宿主参数，便于回溯）。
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
use crate::llm::{validate_name, CheckState, LlmProfile, Os, ProfileStore};
use crate::replay_picker::{PickerAction, ReplayPicker};
use engine::TeamAssignment;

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
        let lang = Lang::from_zh(zh);
        match self {
            Opponent::OfficialAi => l10n::ui(lang, "opp_official_ai"),
            Opponent::PythonDemo => l10n::ui(lang, "opp_python_demo"),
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AiLevel {
    Rookie,
    Weak,
    Medium,
    Master,
}

/// 菜单默认难度：新手（给真人留出学习空间）。
const DEFAULT_AI_LEVEL: AiLevel = AiLevel::Rookie;

impl AiLevel {
    pub fn label(self, zh: bool) -> &'static str {
        let lang = Lang::from_zh(zh);
        match self {
            AiLevel::Rookie => l10n::ui(lang, "level_rookie"),
            AiLevel::Weak => l10n::ui(lang, "level_weak"),
            AiLevel::Medium => l10n::ui(lang, "level_medium"),
            AiLevel::Master => l10n::ui(lang, "level_master"),
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            AiLevel::Rookie => AiLevel::Weak,
            AiLevel::Weak => AiLevel::Medium,
            AiLevel::Medium => AiLevel::Master,
            AiLevel::Master => AiLevel::Rookie,
        }
    }

    pub fn cli(self) -> &'static str {
        match self {
            AiLevel::Rookie => "rookie",
            AiLevel::Weak => "weak",
            AiLevel::Medium => "medium",
            AiLevel::Master => "master",
        }
    }
}

/// 旁观/本地 AI 代打使用的席位号（不与参赛席位 0..=4 冲突）。
pub const SPECTATOR_SLOT: u8 = 8;

/// 对局模式（决定席位数/队伍/真人位置）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GameMode {
    /// 传统 1v1：真人席位 1、AI 席位 0。
    Duel,
    /// 自由混战：5 席各一队，真人席位 0。
    Ffa5,
    /// 1v4：真人席位 0（地图中心）对 4 个结盟 AI。
    OneVFour,
}

impl GameMode {
    pub fn seats(self) -> u8 {
        match self {
            GameMode::Duel => 2,
            _ => 5,
        }
    }

    pub fn teams(self) -> TeamAssignment {
        match self {
            GameMode::Duel => TeamAssignment::new(vec![0, 1]).expect("duel teams"),
            GameMode::Ffa5 => TeamAssignment::ffa(5),
            GameMode::OneVFour => TeamAssignment::new(vec![0, 1, 1, 1, 1]).expect("1v4 teams"),
        }
    }

    pub fn human_slot(self) -> u8 {
        match self {
            GameMode::Duel => 1,
            _ => 0,
        }
    }

    pub fn bot_slots(self) -> Vec<u8> {
        match self {
            GameMode::Duel => vec![0],
            _ => vec![1, 2, 3, 4],
        }
    }

    /// Python 示例 Bot 的席位（当前固定坐 0 号席）。
    pub fn python_demo_slot() -> u8 {
        0
    }

    pub fn label(self, zh: bool) -> &'static str {
        let lang = Lang::from_zh(zh);
        match self {
            GameMode::Duel => if zh { "1v1" } else { "1V1" },
            GameMode::Ffa5 => l10n::ui(lang, "mode_ffa5"),
            GameMode::OneVFour => if zh { "1v4" } else { "1V4" },
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            GameMode::Duel => GameMode::Ffa5,
            GameMode::Ffa5 => GameMode::OneVFour,
            GameMode::OneVFour => GameMode::Duel,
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
        let lang = Lang::from_zh(zh);
        match self {
            MySeat::Human => l10n::ui(lang, "seat_me"),
            MySeat::LocalAi => l10n::ui(lang, "seat_local_ai"),
        }
    }
}

/// 本地 AI 代打风格：全权（模型逐条指令，默认）/ 指挥（模型定战略 + 本地执行器）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Full,
    Hybrid,
}

impl Style {
    pub fn cycle(self) -> Self {
        match self {
            Style::Full => Style::Hybrid,
            Style::Hybrid => Style::Full,
        }
    }
    pub fn label(self, zh: bool) -> &'static str {
        let lang = Lang::from_zh(zh);
        match self {
            Style::Full => l10n::ui(lang, "style_full"),
            Style::Hybrid => l10n::ui(lang, "style_hybrid"),
        }
    }
    pub fn cli(self) -> &'static str {
        match self {
            Style::Full => "full",
            Style::Hybrid => "hybrid",
        }
    }
}

/// 节奏默认值跟随风格：用户没手动改过时，指挥 5 秒、全权 3 秒。
pub fn cadence_for_style(style: Style, touched: bool, current: u64) -> u64 {
    if touched {
        current
    } else {
        match style {
            Style::Hybrid => 5,
            Style::Full => 3,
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
    /// 代打风格：全权 / 指挥
    pub style: Style,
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

/// 粘贴：**替换**该栏内容（清洗控制字符、超上限截断、不写换行进配置）。
///
/// 地址/密钥这类字段，粘贴的语义几乎总是「换成我剪贴板里这份」；
/// 追加会把旧前缀留在前面（例如预填的 Ollama 地址），反而容易出错。
pub fn paste(f: &mut AiForm, fld: Field, text: &str) {
    let limit = field_limit(fld);
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect();
    *field_slot(f, fld) = clean;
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
        return Err(l10n::t("remember_key_off").to_string());
    }
    let name = validate_name(&f.name)?;
    let base_url = f.base_url.trim();
    let model = f.model.trim();
    if base_url.is_empty() {
        return Err(l10n::t("profile_url_empty").to_string());
    }
    if model.is_empty() {
        return Err(l10n::t("profile_model_empty").to_string());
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

/// 菜单动作：开局或回放对局文件。
pub enum MenuAction {
    Play(Launch),
    Replay(PathBuf),
}

/// 菜单产出的开局参数（全部会变成子进程命令行参数）。
pub struct Launch {
    pub map: PathBuf,
    pub seed: u64,
    pub speed_permille: u64,
    pub opponent: Opponent,
    pub ai_level: AiLevel,
    pub mode: GameMode,
    /// `0` = 自动（开局前一刻分配端口；`launcher::prepare_game` 负责）。
    pub port: u16,
    pub log_path: PathBuf,
    /// 是否录制完整对局（`*.ndjson` + 旁车 + 结束时对局包）；默认开启。
    pub record: bool,
    /// 我的席位：我自己 / 本地 AI 代打。
    pub my_seat: MySeat,
    /// 本地 AI 模式的本局参数（`None` = 我自己玩）。
    pub llm: Option<LlmLaunch>,
}


// ---------------------------------------------------------------------------
// 本地 AI 配置模态（布局纯函数 + 状态 + 绘制/输入）
// ---------------------------------------------------------------------------

/// 配置模态尺寸：居中 780×520（1280×720 窗口下留足边距）。
pub fn modal_rect(sw: f32, sh: f32) -> (f32, f32, f32, f32) {
    ((sw - 780.0) / 2.0, (sh - 520.0) / 2.0, 780.0, 520.0)
}

/// 四个输入框的矩形（行高 42，从模态顶部 +100 起）。
pub fn modal_field_rect(sw: f32, sh: f32, fld: Field) -> (f32, f32, f32, f32) {
    let (mx, my, ..) = modal_rect(sw, sh);
    let idx = match fld {
        Field::Name => 0.0,
        Field::BaseUrl => 1.0,
        Field::Model => 2.0,
        Field::ApiKey => 3.0,
    };
    (mx + 118.0, my + 100.0 + idx * 42.0, 620.0, 30.0)
}

/// 模态里的按钮。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModalButton {
    Prev,
    Next,
    Save,
    Delete,
    New,
    Check,
    Paste,
    Close,
}

/// 模态按钮矩形。
pub fn modal_button_rect(sw: f32, sh: f32, which: ModalButton) -> (f32, f32, f32, f32) {
    let (mx, my, ..) = modal_rect(sw, sh);
    match which {
        ModalButton::Close => (mx + 740.0, my + 10.0, 30.0, 26.0),
        ModalButton::Prev => (mx + 118.0, my + 58.0, 32.0, 28.0),
        ModalButton::Next => (mx + 468.0, my + 58.0, 32.0, 28.0),
        ModalButton::Save => (mx + 512.0, my + 58.0, 84.0, 28.0),
        ModalButton::Delete => (mx + 604.0, my + 58.0, 84.0, 28.0),
        ModalButton::New => (mx + 696.0, my + 58.0, 68.0, 28.0),
        ModalButton::Check => (mx + 118.0, my + 372.0, 110.0, 32.0),
        ModalButton::Paste => (mx + 690.0, my + 372.0, 74.0, 32.0),
    }
}

/// 表单与已保存档案是否有差异（决定 Esc 是否要二次确认）。
pub fn modal_dirty(form: &AiForm, saved: Option<&LlmProfile>) -> bool {
    match saved {
        Some(p) => {
            form.name != p.name
                || form.base_url != p.base_url
                || form.model != p.model
                || form.api_key != p.api_key
                || form.cadence_secs != p.cadence_secs
        }
        None => {
            !form.name.is_empty()
                || !form.base_url.is_empty()
                || !form.model.is_empty()
                || !form.api_key.is_empty()
        }
    }
}

/// 本地 AI 模式默认 0.5×（用户自己动过速度就不覆盖）。
pub fn default_speed_idx(seat: MySeat, touched: bool, current: usize) -> usize {
    if seat == MySeat::LocalAi && !touched {
        0
    } else {
        current
    }
}

/// 清空某字段（最简的「替换」入口：⌘A / ⌘U）。
pub fn clear_field(f: &mut AiForm, fld: Field) {
    field_slot(f, fld).clear();
}

/// 路径显示：Windows 把 `%APPDATA%` 前缀缩成 `%APPDATA%`，其余平台把 HOME 缩成 `~`。
pub fn pretty_path(path: &std::path::Path) -> String {
    if cfg!(windows) {
        let base = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("USERPROFILE").ok().filter(|s| !s.is_empty()).map(|u| {
                    format!("{}\\AppData\\Roaming", u.trim_end_matches(['\\', '/']))
                })
            });
        return pretty_path_for(path, Os::Windows, base.as_deref());
    }
    let home = std::env::var("HOME").ok();
    pretty_path_for(path, if cfg!(target_os = "macos") { Os::Mac } else { Os::Linux }, home.as_deref())
}

/// 纯函数版（便于单测）：非 Windows 用 `~` 缩 HOME；Windows 用 `%APPDATA%`。
pub fn pretty_path_for(path: &std::path::Path, os: Os, base: Option<&str>) -> String {
    let s = path.to_string_lossy().to_string();
    let Some(b) = base.filter(|b| !b.is_empty()) else {
        return s;
    };
    if os == Os::Windows {
        let b = b.trim_end_matches(['\\', '/']);
        if let Some(rest) = s.strip_prefix(b) {
            return format!("%APPDATA%{rest}");
        }
        s
    } else if let Some(rest) = s.strip_prefix(b) {
        format!("~{rest}")
    } else {
        s
    }
}

/// 旧名保留：按 HOME 缩 `~`。
#[allow(dead_code)]
pub fn pretty_path_with(path: &std::path::Path, home: Option<&str>) -> String {
    pretty_path_for(path, Os::Mac, home)
}

/// 本地 AI 代打目前只支持 1v1（多席位模式还没接替身 Bot）。
pub fn seat_mode_blocked(seat: MySeat, mode: GameMode) -> bool {
    seat == MySeat::LocalAi && mode != GameMode::Duel
}

/// 检测结果只对「跑检测时那份表单」有效（地址/模型任一改动即作废）。
pub fn check_subject_matches(subject: &(String, String), form: &AiForm) -> bool {
    subject.0.trim() == form.base_url.trim() && subject.1.trim() == form.model.trim()
}

/// 检测通过且模型字段为空时，把探测到的模型名填回表单（否则开局闸门会拦）。
pub fn adopt_ready_model(form: &mut AiForm, check: &CheckState) {
    if let CheckState::Ready { model, .. } = check {
        if form.model.trim().is_empty() {
            form.model = model.clone();
        }
    }
}

/// 配置模态的完整状态（跨帧保留）。
pub struct AiModalState {
    pub open: bool,
    pub store: ProfileStore,
    pub form: AiForm,
    /// 当前表单对应的已保存档案（`None` = 临时/新建）。
    pub saved: Option<LlmProfile>,
    pub focus: Option<Field>,
    pub check: CheckState,
    pub handle: Option<crate::llm::CheckHandle>,
    /// 检测中点了「开始游戏」：检测结束后自动继续开局。
    pub pending_start: bool,
    /// 错误/提示行（保存成功也会写这里）。
    pub error: Option<String>,
    /// Esc 二次确认（有未保存改动时）。
    pub confirm_close: bool,
    /// 用户在模态里手动调过节奏（切风格时就不覆盖默认值）。
    pub cadence_touched: bool,
}

impl Default for AiModalState {
    fn default() -> Self {
        AiModalState {
            open: false,
            store: ProfileStore::default(),
            form: AiForm::default(),
            saved: None,
            focus: None,
            check: CheckState::NotConfigured,
            handle: None,
            pending_start: false,
            error: None,
            confirm_close: false,
            cadence_touched: false,
        }
    }
}

impl AiModalState {
    /// 从磁盘读档案；有选中档案就填进表单，否则用 Ollama 默认值。
    pub fn load() -> Self {
        let (store, warn) = ProfileStore::load(&crate::llm::profiles_path());
        let picked = store.selected_profile().cloned().or_else(|| store.profiles.first().cloned());
        let mut st = AiModalState { store, error: warn, ..Default::default() };
        match picked {
            Some(p) => {
                st.form = form_from_profile(&p);
                st.saved = Some(p);
            }
            None => st.form = AiForm::new_profile(),
        }
        st
    }

    /// 依据当前表单判断徽标（主菜单行用）。
    fn badge(&self, lang: Lang) -> String {
        match (&self.check, self.saved.as_ref()) {
            (CheckState::Ready { model, latency_ms }, _) => {
                format!("✓ {} {model} · {latency_ms}ms", l10n::ui(lang, "ready_badge"))
            }
            (CheckState::Checking, _) => l10n::ui(lang, "checking").to_string(),
            (CheckState::Failed { .. }, _) => {
                format!("✗ {}", l10n::ui(lang, "check_failed"))
            }
            (_, Some(p)) => format!("· {} ({})", l10n::ui(lang, "not_checked"), p.name),
            (_, None) => format!("— {}", l10n::ui(lang, "not_configured")),
        }
    }

    /// 切换档案（delta = ±1）。
    fn cycle_profile(&mut self, delta: isize) {
        if matches!(self.check, CheckState::Checking) || self.store.profiles.is_empty() {
            return;
        }
        let n = self.store.profiles.len() as isize;
        let cur = self
            .saved
            .as_ref()
            .and_then(|p| self.store.profiles.iter().position(|x| x.name == p.name))
            .map(|i| i as isize)
            .unwrap_or(0);
        let idx = ((cur + delta) % n + n) % n;
        let p = self.store.profiles[idx as usize].clone();
        self.form = form_from_profile(&p);
        self.store.selected = Some(p.name.clone());
        self.saved = Some(p);
        self.check = CheckState::Unchecked;
        self.error = None;
    }

    /// 保存当前表单（失败只提示，不影响开局）。
    fn save_form(&mut self) {
        let p = match profile_from_form(&self.form) {
            Ok(p) => p,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        if let Err(e) = self.store.upsert(p.clone()) {
            self.error = Some(e);
            return;
        }
        self.store.selected = Some(p.name.clone());
        self.form.name = p.name.clone();
        self.saved = Some(p);
        self.error = match self.store.save(&crate::llm::profiles_path()) {
            Ok(()) => Some(l10n::t("profile_saved").to_string()),
            Err(e) => Some(e),
        };
    }

    /// 删除当前档案。
    fn delete_profile(&mut self) {
        let Some(p) = self.saved.clone() else {
            self.error = Some(l10n::t("profile_nothing_delete").to_string());
            return;
        };
        self.store.remove(&p.name);
        self.saved = None;
        self.store.selected = self.store.profiles.first().map(|x| x.name.clone());
        self.form = match self.store.selected_profile() {
            Some(next) => form_from_profile(next),
            None => AiForm::new_profile(),
        };
        self.error = self.store.save(&crate::llm::profiles_path()).err();
    }

    /// 起一次检测（可在检测中重复点：忽略）。
    fn start_check(&mut self) {
        if matches!(self.check, CheckState::Checking) {
            return;
        }
        match crate::llm::start_check(
            self.form.base_url.trim(),
            self.form.model.trim(),
            &self.form.api_key,
        ) {
            Ok(h) => {
                self.handle = Some(h);
                self.check = CheckState::Checking;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// 字段被编辑 → 检测状态作废。
    fn mark_edited(&mut self) {
        if !matches!(self.check, CheckState::Checking) {
            self.check = CheckState::Unchecked;
        }
    }
}

/// 模态这一帧的动作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModalAction {
    None,
    Close,
}

/// 画配置模态并处理输入（模态打开时独占输入）。
pub fn modal_frame(ai: &mut AiModalState, font: Option<&Font>, lang: Lang) -> ModalAction {
    let (sw, sh) = (screen_width(), screen_height());
    let (mx, my, mw, mh) = modal_rect(sw, sh);
    let (mxp, myp) = mouse_position();
    let pressed = is_mouse_button_pressed(MouseButton::Left);
    let checking = matches!(ai.check, CheckState::Checking);

    // 背景压暗 + 面板
    draw_rectangle(0.0, 0.0, sw, sh, art::c(0x000000));
    draw_rectangle(0.0, 0.0, sw, sh, Color::new(0.0, 0.0, 0.0, 0.62));
    panel(mx, my, mw, mh, PANEL);
    let title = l10n::ui(lang, "modal_title");
    l10n::text(font, title, mx + 24.0, my + 30.0, 18.0, art::c(ACCENT));

    if button(font, modal_button_rect(sw, sh, ModalButton::Close), "×", false, 16.0, mxp, myp, pressed) {
        return ModalAction::Close;
    }

    // 档案行
    l10n::text(font, l10n::ui(lang, "ai_profiles"), mx + 24.0, my + 78.0, 15.0, art::c(TEXT));
    let count_txt = format!(
        "{}/{}",
        ai.store.profiles.len(),
        crate::llm::MAX_PROFILES
    );
    l10n::text(font, &count_txt, mx + 66.0, my + 78.0, 12.0, art::c(DIM));
    if button(font, modal_button_rect(sw, sh, ModalButton::Prev), "<", false, 14.0, mxp, myp, pressed) && !checking {
        ai.cycle_profile(-1);
    }
    let name_box = (mx + 156.0, my + 58.0, 304.0, 28.0);
    panel(name_box.0, name_box.1, name_box.2, name_box.3, PANEL_DARK);
    let shown_name = ai
        .saved
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| l10n::ui(lang, "modal_unsaved_profile").to_string());
    l10n::text(font, &shown_name, name_box.0 + 10.0, name_box.1 + 20.0, 14.0, art::c(TEXT));
    if button(font, modal_button_rect(sw, sh, ModalButton::Next), ">", false, 14.0, mxp, myp, pressed) && !checking {
        ai.cycle_profile(1);
    }
    let can_save = ai.form.remember_key && !checking;
    if button(font, modal_button_rect(sw, sh, ModalButton::Save), l10n::ui(lang, "save"), can_save, 14.0, mxp, myp, pressed) && can_save {
        ai.save_form();
    }
    let can_del = ai.saved.is_some() && !checking;
    if button(font, modal_button_rect(sw, sh, ModalButton::Delete), l10n::ui(lang, "delete"), can_del, 14.0, mxp, myp, pressed) && can_del {
        ai.delete_profile();
    }
    let can_new = !checking && ai.store.profiles.len() < crate::llm::MAX_PROFILES;
    if button(font, modal_button_rect(sw, sh, ModalButton::New), l10n::ui(lang, "new_profile"), can_new, 14.0, mxp, myp, pressed) && can_new {
        // 新建：清空表单、脱离当前档案（保存时用新名字落盘 —— 多档案入口）。
        ai.form = AiForm::new_profile();
        ai.saved = None;
        ai.check = CheckState::Unchecked;
        ai.error = None;
        ai.confirm_close = false;
        ai.focus = Some(Field::Name);
    }

    // 四个输入框
    let labels = [
        (Field::Name, l10n::ui(lang, "name")),
        (Field::BaseUrl, l10n::ui(lang, "base_url")),
        (Field::Model, l10n::ui(lang, "model")),
        (Field::ApiKey, l10n::ui(lang, "api_key")),
    ];
    let mut edited = false;
    for (fld, label) in labels {
        let r = modal_field_rect(sw, sh, fld);
        l10n::text(font, label, mx + 24.0, r.1 + 20.0, 14.0, art::c(DIM));
        let focused = ai.focus == Some(fld);
        panel(r.0, r.1, r.2, r.3, if focused { 0x222a31 } else { PANEL_DARK });
        if hit(r, mxp, myp) && pressed {
            ai.focus = Some(fld);
        }
        // 密钥：非聚焦时掩码
        let raw = field_text(&ai.form, fld);
        let text = if fld == Field::ApiKey && !focused && !raw.is_empty() {
            "•".repeat(raw.chars().count().min(16))
        } else {
            raw.to_string()
        };
        let dim = l10n::measure(font, &text, 14.0);
        // 超宽时显示尾部（像终端一样看重最近输入）
        let mut shown = text.clone();
        if dim.width > r.2 - 20.0 {
            let keep = ((r.2 - 20.0) / (dim.width / text.chars().count().max(1) as f32)) as usize;
            let start = text.chars().count().saturating_sub(keep);
            shown = text.chars().skip(start).collect();
        }
        l10n::text(font, &shown, r.0 + 8.0, r.1 + 20.0, 14.0, art::c(TEXT));
        if focused {
            let cw = l10n::measure(font, &shown, 14.0).width;
            draw_line(r.0 + 8.0 + cw, r.1 + 6.0, r.0 + 8.0 + cw, r.1 + 24.0, 1.5, art::c(ACCENT));
        }
    }

    // 键盘输入（聚焦框）
    if let Some(fld) = ai.focus {
        if !checking {
            while let Some(ch) = get_char_pressed() {
                apply_char(&mut ai.form, fld, ch);
                edited = true;
            }
            if is_key_pressed(KeyCode::Backspace) {
                backspace(&mut ai.form, fld);
                edited = true;
            }
            let paste_key = is_key_down(KeyCode::LeftControl)
                || is_key_down(KeyCode::RightControl)
                || is_key_down(KeyCode::LeftSuper)
                || is_key_down(KeyCode::RightSuper);
            if paste_key && is_key_pressed(KeyCode::V) {
                if let Some(txt) = macroquad::miniquad::window::clipboard_get() {
                    paste(&mut ai.form, fld, &txt);
                    edited = true;
                }
            }
            // ⌘A / ⌘U：清空该栏（没有选区模型，等价于「全选后覆盖」）。
            if paste_key && (is_key_pressed(KeyCode::A) || is_key_pressed(KeyCode::U)) {
                clear_field(&mut ai.form, fld);
                edited = true;
            }
        }
    }
    if is_key_pressed(KeyCode::Tab) {
        ai.focus = match ai.focus {
            None => Some(Field::Name),
            Some(Field::Name) => Some(Field::BaseUrl),
            Some(Field::BaseUrl) => Some(Field::Model),
            Some(Field::Model) => Some(Field::ApiKey),
            Some(Field::ApiKey) => None,
        };
    }
    if edited {
        ai.mark_edited();
    }

    // 记住密钥（= 保存开关）
    let cb = (mx + 118.0, my + 272.0, 18.0, 18.0);
    let box_on = ai.form.remember_key;
    panel(cb.0, cb.1, cb.2, cb.3, if box_on { 0x2f4a35 } else { PANEL_DARK });
    if box_on {
        l10n::text(font, "✓", cb.0 + 3.0, cb.1 + 15.0, 14.0, art::c(GREEN));
    }
    if hit((cb.0, cb.1, cb.2 + 320.0, cb.3), mxp, myp) && pressed {
        ai.form.remember_key = !box_on;
    }
    l10n::text(font, l10n::ui(lang, "remember_key"), cb.0 + 28.0, cb.1 + 14.0, 13.0, art::c(TEXT));

    // 节奏
    l10n::text(font, l10n::ui(lang, "cadence"), mx + 24.0, my + 320.0, 14.0, art::c(DIM));
    let cadence_txt =
        l10n::fmt_lang(lang, "modal_cadence_value", &[&ai.form.cadence_secs.to_string()]);
    if button(font, (mx + 118.0, my + 302.0, 30.0, 26.0), "<", false, 14.0, mxp, myp, pressed) {
        ai.form.cadence_secs = [2, 3, 5, 10]
            .iter()
            .rev()
            .copied()
            .find(|v| *v < ai.form.cadence_secs)
            .unwrap_or(10);
        ai.cadence_touched = true;
    }
    if button(font, (mx + 240.0, my + 302.0, 30.0, 26.0), ">", false, 14.0, mxp, myp, pressed) {
        ai.form.cadence_secs = [2, 3, 5, 10]
            .iter()
            .copied()
            .find(|v| *v > ai.form.cadence_secs)
            .unwrap_or(2);
        ai.cadence_touched = true;
    }
    l10n::text(font, &cadence_txt, mx + 158.0, my + 320.0, 14.0, art::c(TEXT));

    // 检测
    if button(font, modal_button_rect(sw, sh, ModalButton::Check), l10n::ui(lang, "check"), !checking, 15.0, mxp, myp, pressed) && !checking {
        ai.start_check();
    }
    if is_key_pressed(KeyCode::Enter) && !checking {
        ai.start_check();
    }
    if button(font, modal_button_rect(sw, sh, ModalButton::Paste), l10n::ui(lang, "paste"), !checking, 14.0, mxp, myp, pressed) && !checking {
        if let Some(fld) = ai.focus {
            if let Some(txt) = macroquad::miniquad::window::clipboard_get() {
                paste(&mut ai.form, fld, &txt);
                ai.mark_edited();
                ai.error = None;
            }
        } else {
            ai.error = Some(l10n::ui(lang, "paste_first").to_string());
        }
    }
    // 配置文件位置（方便直接改 json；显示时把 HOME 缩成 ~）。
    let cfg_path = pretty_path(&crate::llm::profiles_path());
    l10n::text(
        font,
        &format!("{}: {cfg_path}", l10n::ui(lang, "modal_config_file")),
        mx + 24.0,
        my + 438.0,
        11.0,
        art::c(DIM),
    );
    // 明文密钥风险提示（不接入系统凭据管理器）。
    l10n::text(
        font,
        &l10n::fmt_lang(lang, "key_plaintext_hint", &[&cfg_path]),
        mx + 24.0,
        my + 454.0,
        11.0,
        art::c(DIM),
    );
    let status = ai.badge(lang);
    let (scol, stext) = match &ai.check {
        CheckState::Ready { .. } => (0x8ae09a, status),
        CheckState::Checking => (ACCENT, status),
        CheckState::Failed { error, hint } => (
            0xe06a6a,
            if hint.is_empty() {
                error.clone()
            } else {
                format!("{error} · {hint}")
            },
        ),
        _ => (DIM, status),
    };
    l10n::text(font, &stext, mx + 240.0, my + 392.0, 13.0, art::c(scol));
    if let Some(err) = &ai.error {
        l10n::text(font, err, mx + 118.0, my + 416.0, 13.0, art::c(0xe06a6a));
    }
    l10n::text(font, l10n::ui(lang, "ai_hint"), mx + 24.0, my + 486.0, 12.5, art::c(DIM));

    // Esc：有未保存改动要按两次
    if is_key_pressed(KeyCode::Escape) {
        if modal_dirty(&ai.form, ai.saved.as_ref()) && !ai.confirm_close {
            ai.confirm_close = true;
        } else {
            return ModalAction::Close;
        }
    }
    if ai.confirm_close {
        l10n::text(font, l10n::ui(lang, "unsaved"), mx + 24.0, my + 470.0, 13.0, art::c(0xe06a6a));
    }
    ModalAction::None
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

/// 地图席位数（初始实体 owner 去重；解析失败/无初始实体 → `None`）。
pub fn map_seat_count(path: &std::path::Path) -> Option<u8> {
    let text = std::fs::read_to_string(path).ok()?;
    let map = engine::MapData::from_toml(&text).ok()?;
    let owners: std::collections::BTreeSet<u8> = map.initial.iter().map(|e| e.owner).collect();
    if owners.is_empty() {
        None
    } else {
        Some(owners.len() as u8)
    }
}

/// 只保留与模式席位数一致的地图（解析失败/席位数不符都跳过）。
/// R4：自由混战默认优先 ring_128_5p（环形等距布局）。
pub fn maps_for_mode(paths: Vec<PathBuf>, mode: GameMode) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = paths
        .into_iter()
        .filter(|p| map_seat_count(p) == Some(mode.seats()))
        .collect();
    if mode == GameMode::Ffa5 {
        out.sort_by_key(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if stem == "ring_128_5p" { 0 } else { 1 }
        });
    }
    out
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
fn make_random_map(seed: u64, mode: GameMode) -> Result<PathBuf, String> {
    let (_, rules) = engine::load_data(std::path::Path::new("data/maps/duel_64.toml"))
        .map_err(|e| l10n::fmt("menu_load_rules_failed", &[&e.to_string()]))?;
    let (w, h) = if mode.seats() == 5 { (128, 128) } else { (64, 64) };
    let map = engine::mapgen::generate(
        &engine::mapgen::MapGenParams { seed, w, h, players: mode.seats(), ..Default::default() },
        &rules,
    )
    .map_err(|e| l10n::fmt("menu_gen_map_failed", &[&e.to_string()]))?;
    let path = PathBuf::from("data/maps").join(gen_map_filename(now_secs(), seed));
    std::fs::write(&path, map.to_toml(&format!("gen-seed{seed}")))
        .map_err(|e| l10n::fmt("menu_write_map_failed", &[&e.to_string()]))?;
    Ok(path)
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
    let maps = maps_for_mode(scan_maps(), GameMode::Duel);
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
        ai_level: DEFAULT_AI_LEVEL,
        mode: GameMode::Duel,
        port: 0,
        log_path: log_path_for(seed),
        record: true,
        my_seat: MySeat::Human,
        llm: None,
    }
}

/// 表单行数：地图 / 模式 / 对手 / 我的席位 / 代打风格 / 初始速度（种子不展示，自动随机）。
const FORM_ROWS: usize = 6;

/// 开局菜单布局（纯计算，便于单测防重叠）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct MenuLayout {
    /// 面板矩形（x, y, w, h）。
    panel: (f32, f32, f32, f32),
    /// 第一行表单的 y（按钮顶；字号基线 = y + 24）。
    first_row_y: f32,
    /// 行高。
    row_h: f32,
    /// 端口行顶（标签基线 = port_y + 24）。
    port_y: f32,
    /// 日志行顶（标签基线 = log_y + 24）。
    log_y: f32,
    /// 默认规则 / 错误状态行的文字基线。
    status_y: f32,
    /// 开始 / 回放 / 退出按钮矩形。
    start_r: (f32, f32, f32, f32),
    replay_r: (f32, f32, f32, f32),
    quit_r: (f32, f32, f32, f32),
}

fn menu_layout() -> MenuLayout {
    let (px, py, pw) = (290.0, 96.0, 700.0);
    let row_h = 54.0;
    let first_row_y = py + 26.0;
    let port_y = first_row_y + FORM_ROWS as f32 * row_h;
    let log_y = port_y + 34.0;
    // 状态行落在日志下方、按钮上方：基线距日志基线 46px。
    let status_y = log_y + 70.0;
    let button_y = status_y + 24.0;
    // 面板底部 = 按钮底部 + 30px 内边距。
    let ph = button_y + 54.0 + 30.0 - py;
    MenuLayout {
        panel: (px, py, pw, ph),
        first_row_y,
        row_h,
        port_y,
        log_y,
        status_y,
        start_r: (px + 60.0, button_y, 220.0, 54.0),
        replay_r: (px + 300.0, button_y, 190.0, 54.0),
        quit_r: (px + 510.0, button_y, 130.0, 54.0),
    }
}

/// 开局闸门决策（纯函数，便于单测）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateAction {
    Start,
    OpenModal,
    WaitCheck,
    StartCheck,
}

pub fn start_gate(reason: Option<BlockReason>) -> GateAction {
    match reason {
        None => GateAction::Start,
        Some(BlockReason::CheckFailed) | Some(BlockReason::NeedFields) => GateAction::OpenModal,
        Some(BlockReason::Checking) => GateAction::WaitCheck,
        Some(BlockReason::NeedCheck) => GateAction::StartCheck,
    }
}

/// 跑菜单直到用户点「开始游戏」/回放对局或退出（返回 `None`）。
/// `error` = 上一次启动/回放失败的提示（返回菜单继续改配置）。
pub async fn run(font: Option<&Font>, lang: Lang, error: Option<String>) -> Option<MenuAction> {
    let zh = lang.zh();
    let mut picker = ReplayPicker::new();
    let all_maps = scan_maps();
    let mut mode = GameMode::Duel;
    let mut maps = maps_for_mode(all_maps.clone(), mode);
    // 菜单默认停在 field_96（大图）；没有就第一张。
    let mut map_idx: usize = maps
        .iter()
        .position(|p| p.file_stem().and_then(|s| s.to_str()) == Some("field_96"))
        .unwrap_or(0);
    let mut opponent = Opponent::OfficialAi;
    let mut ai_level = DEFAULT_AI_LEVEL;
    let mut my_seat = MySeat::Human;
    let mut style = Style::Full;
    let mut speed_touched = false;
    let mut ai = AiModalState::load();
    let mut start_now = false;
    let mut record = true;
    let seed = random_seed();
    let mut speed_idx: usize = 1; // 1×

    let mut status = error;
    loop {
        // 菜单用系统光标（游戏内才隐藏并自绘）。
        show_mouse(true);
        let (mx, my) = mouse_position();
        let pressed = is_mouse_button_pressed(MouseButton::Left);
        let (sw, sh) = (screen_width(), screen_height());

        // 检测结果轮询：无论模态开没开都要跑（检测期间点过「开始」则自动续开局）。
        if let Some(mut h) = ai.handle.take() {
            match h.poll() {
                Some(out) => {
                    if check_subject_matches(&h.subject, &ai.form) {
                        ai.check.apply(out);
                        adopt_ready_model(&mut ai.form, &ai.check);
                    } else {
                        // 检测跑完后表单已被改：结果作废，别让它冒充新配置。
                        ai.check = CheckState::Unchecked;
                    }
                    if ai.pending_start {
                        ai.pending_start = false;
                        if matches!(ai.check, CheckState::Ready { .. }) {
                            start_now = true;
                        } else {
                            ai.open = true;
                        }
                    }
                }
                None => ai.handle = Some(h),
            }
        }
        // 模态打开时独占输入：只画模态，不响应主菜单。
        if ai.open {
            if modal_frame(&mut ai, font, lang) == ModalAction::Close {
                ai.open = false;
                ai.confirm_close = false;
            }
            next_frame().await;
            continue;
        }
        if picker.open {
            clear_background(art::c(0x0b0d10));
            match crate::replay_picker::frame(&mut picker, font, lang) {
                PickerAction::Open(p) => return Some(MenuAction::Replay(p)),
                PickerAction::Close | PickerAction::None => {}
            }
            next_frame().await;
            continue;
        }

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
        let title = l10n::ui(lang, "menu_title");
        let tw = l10n::measure(font, title, 30.0);
        l10n::text(font, title, (sw - tw.width) / 2.0, 62.0, 30.0, art::c(ACCENT));
        let sub = l10n::ui(lang, "menu_subtitle");
        let swd = l10n::measure(font, sub, 15.0);
        l10n::text(font, sub, (sw - swd.width) / 2.0, 88.0, 15.0, art::c(DIM));

        // 面板（统一布局，状态行不会压住日志行）
        let layout = menu_layout();
        let (px, py, pw, ph) = layout.panel;
        panel(px, py, pw, ph, PANEL);
        let lx = px + 28.0;
        let cx = px + 176.0;
        let rowh = layout.row_h;
        let mut ry = layout.first_row_y;

        // ① 地图（内置图 + 末尾「随机地图」伪项）
        l10n::text(font, l10n::ui(lang, "menu_map"), lx, ry + 24.0, 15.0, art::c(TEXT));
        let total = maps.len() + 1;
        let map_name = if map_idx == maps.len() {
            l10n::ui(lang, "menu_random_map").to_string()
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

        // ② 模式（1v1 / 自由混战 5 / 1v4）
        l10n::text(font, l10n::ui(lang, "menu_mode"), lx, ry + 24.0, 15.0, art::c(TEXT));
        if button(font, (cx, ry + 2.0, 170.0, 30.0), mode.label(zh), true, 15.0, mx, my, pressed) {
            mode = mode.cycle();
            maps = maps_for_mode(all_maps.clone(), mode);
            map_idx = 0;
            if mode != GameMode::Duel {
                opponent = Opponent::OfficialAi;
                // 本地 AI 代打目前只做 1v1：换到 5 席模式就退回「我自己」。
                my_seat = MySeat::Human;
            }
        }
        l10n::text(
            font,
            l10n::ui(lang, "menu_seats_hint"),
            cx + 180.0,
            ry + 23.0,
            12.5,
            art::c(DIM),
        );
        ry += rowh;

        // ③ 对手
        l10n::text(font, l10n::ui(lang, "menu_opponent"), lx, ry + 24.0, 15.0, art::c(TEXT));
        let opponent_on = mode == GameMode::Duel;
        let opp_label = if !opponent_on {
            l10n::ui(lang, "menu_official_x4")
        } else {
            opponent.label(zh)
        };
        if button(font, (cx, ry + 2.0, 160.0, 30.0), opp_label, opponent_on, 15.0, mx, my, pressed)
            && opponent_on
        {
            opponent = opponent.cycle();
        }
        let level_on = opponent == Opponent::OfficialAi;
        let level_txt = if level_on {
            l10n::fmt_lang(lang, "menu_level", &[ai_level.label(zh)])
        } else {
            l10n::ui(lang, "menu_level_none").to_string()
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
        let hint = l10n::ui(
            lang,
            if level_on { "menu_click_switch" } else { "menu_official_only" },
        );
        l10n::text(font, hint, cx + 318.0, ry + 23.0, 12.5, art::c(DIM));
        ry += rowh;

        // ②b 我的席位：我自己 / 本地 AI（+ 配置入口与状态徽标）
        l10n::text(font, l10n::ui(lang, "my_seat"), lx, ry + 24.0, 15.0, art::c(TEXT));
        if button(font, (cx, ry + 2.0, 120.0, 30.0), my_seat.label(zh), my_seat == MySeat::LocalAi, 15.0, mx, my, pressed) {
            my_seat = my_seat.toggle();
            speed_idx = default_speed_idx(my_seat, speed_touched, speed_idx);
        }
        if button(font, (cx + 128.0, ry + 2.0, 90.0, 30.0), l10n::ui(lang, "configure"), true, 14.0, mx, my, pressed) {
            ai.open = true;
        }
        let badge = ai.badge(lang);
        let bcol = match ai.check {
            CheckState::Ready { .. } => 0x8ae09a,
            CheckState::Failed { .. } => 0xe06a6a,
            _ => DIM,
        };
        l10n::text(font, &badge, cx + 232.0, ry + 23.0, 12.5, art::c(bcol));
        ry += rowh;

        // ②c 代打风格：全权 / 指挥（仅「我的席位 = 本地 AI」时可选）
        l10n::text(font, l10n::ui(lang, "style"), lx, ry + 24.0, 15.0, art::c(TEXT));
        let style_on = my_seat == MySeat::LocalAi;
        if button(font, (cx, ry + 2.0, 120.0, 30.0), style.label(zh), style_on && style == Style::Hybrid, 15.0, mx, my, pressed) && style_on {
            style = style.cycle();
            ai.form.cadence_secs = cadence_for_style(style, ai.cadence_touched, ai.form.cadence_secs);
        }
        l10n::text(
            font,
            l10n::ui(lang, if style_on { "menu_style_hint_on" } else { "menu_style_hint_off" }),
            cx + 128.0,
            ry + 23.0,
            12.5,
            art::c(DIM),
        );
        ry += rowh;

        // ④ 初始速度
        l10n::text(font, l10n::ui(lang, "menu_speed"), lx, ry + 24.0, 15.0, art::c(TEXT));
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
                speed_touched = true;
            }
        }
        l10n::text(
            font,
            l10n::ui(lang, "menu_speed_hint"),
            cx + 382.0,
            ry + 23.0,
            12.5,
            art::c(DIM),
        );

        // ⑤ 端口 / 日志（自动，免冲突）
        l10n::text(font, l10n::ui(lang, "menu_port"), lx, layout.port_y + 24.0, 15.0, art::c(TEXT));
        l10n::text(
            font,
            l10n::ui(lang, "menu_port_auto"),
            cx,
            layout.port_y + 24.0,
            15.0,
            art::c(TEXT),
        );
        l10n::text(font, l10n::ui(lang, "menu_record"), lx, layout.log_y + 24.0, 15.0, art::c(TEXT));
        let rec_label = l10n::ui(lang, if record { "menu_record_on" } else { "menu_record_off" });
        if button(
            font,
            (cx, layout.log_y + 2.0, 96.0, 30.0),
            rec_label,
            record,
            15.0,
            mx,
            my,
            pressed,
        ) {
            record = !record;
        }
        l10n::text(
            font,
            l10n::ui(lang, if record { "menu_log_placeholder" } else { "menu_log_off" }),
            cx + 108.0,
            layout.log_y + 24.0,
            13.0,
            art::c(DIM),
        );

        // 状态 / 错误
        let (msg, col) = match &status {
            Some(e) => (l10n::fmt_lang(lang, "menu_launch_failed", &[e]), art::c(0xe06a6a)),
            None => (l10n::ui(lang, "menu_default_rules").to_string(), art::c(DIM)),
        };
        l10n::text(font, &msg, lx, layout.status_y, 13.0, col);

        // 开始 / 回放 / 退出
        let start_r = layout.start_r;
        let replay_r = layout.replay_r;
        let quit_r = layout.quit_r;
        let start = button(
            font,
            start_r,
            l10n::ui(lang, "menu_start"),
            true,
            22.0,
            mx,
            my,
            pressed,
        ) || is_key_pressed(KeyCode::Enter);
        let replay_clicked = button(
            font,
            replay_r,
            l10n::ui(lang, "menu_replay"),
            false,
            18.0,
            mx,
            my,
            pressed,
        );
        if button(font, quit_r, l10n::ui(lang, "menu_quit"), false, 18.0, mx, my, pressed)
            || is_key_pressed(KeyCode::Escape)
        {
            std::process::exit(0);
        }
        if replay_clicked {
            picker.open_refresh(std::path::Path::new("out/matches"));
            next_frame().await;
            continue;
        }

        let hint = l10n::ui(lang, "menu_bottom_hint");
        let hw = l10n::measure(font, hint, 13.0);
        l10n::text(font, hint, (sw - hw.width) / 2.0, sh - 28.0, 13.0, art::c(DIM));

        if start || start_now {
            // 开局闸门：本地 AI 必须先检测通过；拦下时把原因放回界面。
            if !start_now {
                if seat_mode_blocked(my_seat, mode) {
                    status = Some(l10n::ui(lang, "menu_local_ai_1v1_only").to_string());
                    next_frame().await;
                    continue;
                }
                let reason = start_blocked_reason(my_seat, &ai.form, &ai.check);
                if reason == Some(BlockReason::NeedFields) {
                    ai.error = Some(l10n::ui(lang, "need_fields").to_string());
                }
                match start_gate(reason) {
                    GateAction::Start => {}
                    GateAction::OpenModal => {
                        ai.open = true;
                        next_frame().await;
                        continue;
                    }
                    GateAction::WaitCheck => {
                        // 检测进行中：不重复触发；每帧让出，等检测结束续开局。
                        ai.pending_start = true;
                        next_frame().await;
                        continue;
                    }
                    GateAction::StartCheck => {
                        // 没检测过点开始：自动检测一次，通过后自动续开局。
                        ai.pending_start = true;
                        ai.start_check();
                        next_frame().await;
                        continue;
                    }
                }
            }
            start_now = false;
            // 启动本身在后台线程跑（launcher::spawn_launch），不阻塞渲染线程。

            // 选中「随机地图」时即时生成（<5ms），失败回菜单显示原因。
            let map = if map_idx < maps.len() {
                maps[map_idx].clone()
            } else {
                match make_random_map(seed, mode) {
                    Ok(p) => p,
                    Err(e) => {
                        status = Some(e);
                        next_frame().await;
                        continue;
                    }
                }
            };
            let llm = if my_seat == MySeat::LocalAi {
                Some(LlmLaunch {
                    base_url: ai.form.base_url.trim().to_string(),
                    model: ai.form.model.trim().to_string(),
                    api_key: ai.form.api_key.clone(),
                    cadence_secs: ai.form.cadence_secs.max(1),
                    profile_name: ai.saved.as_ref().map(|p| p.name.clone()),
                    style,
                })
            } else {
                None
            };
            return Some(MenuAction::Play(Launch {
                map,
                seed,
                speed_permille: crate::ui::SPEED_STEPS[speed_idx],
                opponent,
                ai_level,
                mode,
                port: 0,
                log_path: log_path_for(seed),
                record,
                my_seat,
                llm,
            }));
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

    #[test]
    fn test_default_launch_records_by_default() {
        assert!(default_launch().record);
    }

    #[test]
    fn test_menu_layout_buttons_fit_without_overlap() {
        let l = menu_layout();
        let (px, py, pw, ph) = l.panel;
        for (name, r) in [("start", l.start_r), ("replay", l.replay_r), ("quit", l.quit_r)] {
            assert!(r.0 >= px && r.1 >= py && r.0 + r.2 <= px + pw && r.1 + r.3 <= py + ph, "{name}");
            assert!(l.status_y + 4.0 <= r.1, "{name} 不能压住状态行");
            assert!(r.1 + r.3 <= py + ph, "{name} 在面板内");
        }
        let overlap = |a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)| {
            a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
        };
        assert!(!overlap(l.start_r, l.replay_r));
        assert!(!overlap(l.start_r, l.quit_r));
        assert!(!overlap(l.replay_r, l.quit_r));
    }

    #[test]
    fn test_ai_level_rookie_cycle_and_default() {
        assert_eq!(AiLevel::Rookie.cli(), "rookie");
        assert_eq!(AiLevel::Rookie.label(true), "新手");
        assert_eq!(AiLevel::Rookie.label(false), "ROOKIE");
        assert_eq!(AiLevel::Rookie.cycle(), AiLevel::Weak);
        assert_eq!(AiLevel::Weak.cycle(), AiLevel::Medium);
        assert_eq!(AiLevel::Medium.cycle(), AiLevel::Master);
        assert_eq!(AiLevel::Master.cycle(), AiLevel::Rookie);
        assert_eq!(DEFAULT_AI_LEVEL, AiLevel::Rookie);
        assert_eq!(default_launch().ai_level, AiLevel::Rookie);
    }

    /// 表单布局防重叠：5 行（种子已移除）→ 端口 → 日志 → 默认规则/状态 → 按钮，
    /// 且状态行与按钮都在面板内。
    #[test]
    fn test_menu_layout_has_no_log_status_overlap() {
        let l = menu_layout();
        assert_eq!(FORM_ROWS, 6, "地图/模式/对手/我的席位/代打风格/初始速度，种子不展示");
        assert!(l.port_y >= l.first_row_y + FORM_ROWS as f32 * l.row_h);
        assert!(l.log_y > l.port_y, "日志在端口下方");
        let log_bottom = l.log_y + 24.0 + 4.0;
        let status_top = l.status_y - 16.0;
        assert!(status_top >= log_bottom, "默认规则/状态行不能压住日志行");
        assert!(l.status_y + 4.0 <= l.start_r.1, "默认规则/状态行不能压住按钮");
        assert!(l.start_r.1 + l.start_r.3 <= l.panel.1 + l.panel.3, "按钮在面板内");
        assert!(l.quit_r.1 + l.quit_r.3 <= l.panel.1 + l.panel.3, "退出按钮在面板内");
        assert!(l.status_y + 4.0 <= l.panel.1 + l.panel.3, "状态行在面板内");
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
    fn test_paste_replaces_whole_field() {
        let mut f = AiForm {
            base_url: "http://127.0.0.1:11434/v1".into(),
            ..Default::default()
        };
        paste(&mut f, Field::BaseUrl, "http://127.0.0.1:47831/v1");
        assert_eq!(f.base_url, "http://127.0.0.1:47831/v1");
        let mut g = AiForm { api_key: "old-key".into(), ..Default::default() };
        paste(&mut g, Field::ApiKey, "sk-new\n");
        assert_eq!(g.api_key, "sk-new");
    }

    #[test]
    fn test_pretty_path_hides_home() {
        let p = PathBuf::from("/Users/me/Library/Application Support/show-me-your-ai/llm_profiles.json");
        assert_eq!(
            pretty_path_with(&p, Some("/Users/me")),
            "~/Library/Application Support/show-me-your-ai/llm_profiles.json"
        );
        assert_eq!(
            pretty_path_with(&p, None),
            "/Users/me/Library/Application Support/show-me-your-ai/llm_profiles.json"
        );
    }

    #[test]
    fn test_modal_buttons_do_not_overlap() {
        let b = |w| modal_button_rect(1280.0, 720.0, w);
        let rects = [
            b(ModalButton::Prev),
            b(ModalButton::Next),
            b(ModalButton::Save),
            b(ModalButton::Delete),
            b(ModalButton::New),
        ];
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let (a, c) = (rects[i], rects[j]);
                let overlap = a.0 < c.0 + c.2 && c.0 < a.0 + a.2 && a.1 < c.1 + c.3 && c.1 < a.1 + a.3;
                assert!(!overlap, "按钮 {i} 与 {j} 重叠");
            }
        }
        // 新建按钮不能越出模态右缘
        let (mx, _, mw, _) = modal_rect(1280.0, 720.0);
        let n = b(ModalButton::New);
        assert!(n.0 + n.2 <= mx + mw - 8.0);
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

    #[test]
    fn test_seat_mode_blocked_outside_duel() {
        assert!(!seat_mode_blocked(MySeat::LocalAi, GameMode::Duel));
        assert!(seat_mode_blocked(MySeat::LocalAi, GameMode::Ffa5));
        assert!(seat_mode_blocked(MySeat::LocalAi, GameMode::OneVFour));
        assert!(!seat_mode_blocked(MySeat::Human, GameMode::Ffa5));
    }

    #[test]
    fn test_style_cycle_and_cli() {
        assert_eq!(Style::Full.cycle(), Style::Hybrid);
        assert_eq!(Style::Hybrid.cycle(), Style::Full);
        assert_eq!(Style::Full.cli(), "full");
        assert_eq!(Style::Hybrid.cli(), "hybrid");
        assert_eq!(Style::Full.label(true), "全权");
        assert_eq!(Style::Hybrid.label(true), "指挥");
    }

    #[test]
    fn test_cadence_follows_style_until_touched() {
        assert_eq!(cadence_for_style(Style::Hybrid, false, 3), 5);
        assert_eq!(cadence_for_style(Style::Full, false, 5), 3);
        assert_eq!(cadence_for_style(Style::Hybrid, true, 3), 3);
        assert_eq!(cadence_for_style(Style::Full, true, 8), 8);
    }

    #[test]
    fn test_default_speed_idx_for_local_ai() {
        assert_eq!(default_speed_idx(MySeat::LocalAi, false, 2), 0);
        assert_eq!(default_speed_idx(MySeat::LocalAi, true, 2), 2);
        assert_eq!(default_speed_idx(MySeat::Human, false, 2), 2);
    }

    #[test]
    fn test_clear_field_empties_only_that_field() {
        let mut f = AiForm {
            name: "n".into(),
            base_url: "http://h/v1".into(),
            model: "m".into(),
            api_key: "k".into(),
            ..Default::default()
        };
        clear_field(&mut f, Field::BaseUrl);
        assert_eq!(f.base_url, "");
        assert_eq!(f.model, "m");
        assert_eq!(f.api_key, "k");
        assert_eq!(f.name, "n");
    }

    // ---- 检测与表单绑定（review fix）------------------------------------

    #[test]
    fn test_check_subject_must_match_current_form() {
        let mut f = AiForm {
            base_url: " http://h/v1 ".into(),
            model: "m".into(),
            ..Default::default()
        };
        assert!(check_subject_matches(&("http://h/v1".into(), "m".into()), &f));
        f.model = "other".into();
        assert!(!check_subject_matches(&("http://h/v1".into(), "m".into()), &f));
    }

    #[test]
    fn test_adopt_ready_model_fills_empty_field_only() {
        let mut f = AiForm { base_url: "http://h/v1".into(), ..Default::default() };
        adopt_ready_model(
            &mut f,
            &CheckState::Ready { model: "qwen2.5:14b".into(), latency_ms: 12 },
        );
        assert_eq!(f.model, "qwen2.5:14b");

        f.model = "mine".into();
        adopt_ready_model(
            &mut f,
            &CheckState::Ready { model: "qwen2.5:14b".into(), latency_ms: 12 },
        );
        assert_eq!(f.model, "mine");
    }

    // ---- 配置模态布局（Task 4）------------------------------------------

    #[test]
    fn test_mode_presets() {
        assert_eq!(GameMode::Duel.teams().as_slice(), &[0, 1]);
        assert_eq!(GameMode::Ffa5.teams().as_slice(), &[0, 1, 2, 3, 4]);
        assert_eq!(GameMode::OneVFour.teams().as_slice(), &[0, 1, 1, 1, 1]);
        assert_eq!(GameMode::Duel.human_slot(), 1);
        assert_eq!(GameMode::Ffa5.human_slot(), 0);
        assert_eq!(GameMode::OneVFour.human_slot(), 0);
        assert_eq!(GameMode::Duel.bot_slots(), vec![0]);
        assert_eq!(GameMode::OneVFour.bot_slots(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_spectator_slot_not_a_player_slot() {
        for mode in [GameMode::Duel, GameMode::Ffa5, GameMode::OneVFour] {
            assert!(
                SPECTATOR_SLOT >= mode.seats(),
                "旁观席位 {SPECTATOR_SLOT} 不得落入 {:?} 的参赛席位 0..{}",
                mode,
                mode.seats()
            );
            assert!(!mode.bot_slots().contains(&SPECTATOR_SLOT));
            assert_ne!(SPECTATOR_SLOT, mode.human_slot());
        }
        assert_eq!(GameMode::python_demo_slot(), 0);
    }

    #[test]
    fn test_map_seat_count_reads_initial_owners() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/maps");
        assert_eq!(map_seat_count(&root.join("duel_64.toml")), Some(2));
        assert_eq!(map_seat_count(&root.join("arena_128_5p.toml")), Some(5));
        assert_eq!(map_seat_count(&root.join("does-not-exist.toml")), None);
    }

    #[test]
    fn test_maps_for_mode_filters_by_seats() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/maps");
        let all = vec![root.join("duel_64.toml"), root.join("arena_128_5p.toml")];
        assert_eq!(maps_for_mode(all.clone(), GameMode::Duel).len(), 1);
        assert_eq!(maps_for_mode(all.clone(), GameMode::Ffa5).len(), 1);
        assert_eq!(maps_for_mode(all, GameMode::OneVFour).len(), 1);
    }

    #[test]
    fn test_modal_rect_centered() {
        let (x, y, w, h) = modal_rect(1280.0, 720.0);
        assert_eq!((x, y, w, h), (250.0, 100.0, 780.0, 520.0));
    }

    #[test]
    fn test_modal_fields_do_not_overlap() {
        let (x, y, w, h) = modal_field_rect(1280.0, 720.0, Field::Name);
        let (x2, y2, w2, h2) = modal_field_rect(1280.0, 720.0, Field::BaseUrl);
        assert_eq!((x, w, h), (x2, w2, h2));
        assert!(y2 >= y + h, "上下两行不得重叠");
        let (x3, y3, ..) = modal_field_rect(1280.0, 720.0, Field::ApiKey);
        assert!(y3 >= y2 + h2);
        assert!(x3 >= x);
    }

    #[test]
    fn test_modal_dirty_tracks_form_vs_saved() {
        let p = LlmProfile {
            name: "a".into(),
            base_url: "http://h/v1".into(),
            model: "m".into(),
            api_key: String::new(),
            remember_key: true,
            cadence_secs: 3,
        };
        let mut f = form_from_profile(&p);
        assert!(!modal_dirty(&f, Some(&p)));
        f.model = "m2".into();
        assert!(modal_dirty(&f, Some(&p)));
        assert!(modal_dirty(&f, None));
        assert!(!modal_dirty(&AiForm::default(), None));
    }
    #[test]
    fn test_start_gate_actions() {
        assert_eq!(start_gate(None), GateAction::Start);
        assert_eq!(start_gate(Some(BlockReason::CheckFailed)), GateAction::OpenModal);
        assert_eq!(start_gate(Some(BlockReason::Checking)), GateAction::WaitCheck);
        assert_eq!(start_gate(Some(BlockReason::NeedCheck)), GateAction::StartCheck);
        assert_eq!(start_gate(Some(BlockReason::NeedFields)), GateAction::OpenModal);
    }

    #[test]
    fn test_pretty_path_windows() {
        let p = PathBuf::from(
            "C:\\Users\\a\\AppData\\Roaming\\show-me-your-ai\\llm_profiles.json",
        );
        assert_eq!(
            pretty_path_for(&p, Os::Windows, Some("C:\\Users\\a\\AppData\\Roaming")),
            "%APPDATA%\\show-me-your-ai\\llm_profiles.json"
        );
        assert_eq!(
            pretty_path_for(&p, Os::Windows, None),
            p.to_string_lossy()
        );
    }

}

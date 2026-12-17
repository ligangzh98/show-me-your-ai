//! 本地化：中文/英文语言包 + CJK 字体加载。
//!
//! # 设计
//!
//! - **字体**：启动时按候选路径尝试加载 CJK 字体（可放 `assets/fonts/*.ttf`，
//!   或退到系统自带字体：macOS / Windows）。加载失败 → 自动回落英文，**不显示豆腐块**。
//! - **文案**：条目名/单位名由规则表**能力字段**派生（不依赖 id 顺序），UI 标签集中在此处。
//! - **渲染**：所有文字走 [`text`]，未注入字体时等价于 `draw_text`（ASCII 内置字体）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

use macroquad::prelude::*;

use engine::ruleset::{ItemCategory, ItemDef};

use crate::llm::Os;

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
    pub fn from_zh(zh: bool) -> Lang {
        if zh {
            Lang::Zh
        } else {
            Lang::En
        }
    }
}

/// 进程级当前语言（main 启动时按字体是否加载设置；默认中文，便于单测。
/// 错误信息由深层函数返回，不都带 lang 参数，因此用进程级设置统一口径）。
static CUR_LANG: AtomicU8 = AtomicU8::new(0);

pub fn set_lang(lang: Lang) {
    CUR_LANG.store(if lang.zh() { 0 } else { 1 }, Ordering::SeqCst);
}

pub fn cur() -> Lang {
    if CUR_LANG.load(Ordering::SeqCst) == 0 {
        Lang::Zh
    } else {
        Lang::En
    }
}

/// 字体候选（不含 `GAME_CJK_FONT` 环境变量覆盖，由 [`load_cjk_font`] 前置）。
///
/// Windows 候选人优先 `simhei.ttf`（fontdue/macroquad 对 `.ttc` 字体集合支持
/// 不保证），再退到雅黑/宋体。
pub fn font_candidates(os: Os, windir: Option<&str>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    // 仓库内字体（若用户放了 OFL 字体，优先用）
    for name in ["assets/fonts/NotoSansSC-Regular.ttf", "assets/fonts/SourceHanSansCN-Regular.ttf"] {
        v.push(PathBuf::from(name));
    }
    match os {
        Os::Mac => {
            v.push(PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"));
            v.push(PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"));
            v.push(PathBuf::from("/System/Library/Fonts/PingFang.ttc"));
        }
        Os::Linux => {
            // 常见发行版路径（没有也无妨，加载失败自动回落英文）。
            v.push(PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"));
            v.push(PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"));
        }
        Os::Windows => {
            let root = windir
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("C:\\Windows")
                .trim_end_matches(['\\', '/'])
                .to_string();
            for f in ["simhei.ttf", "msyh.ttc", "msyhbd.ttc", "simsun.ttc"] {
                v.push(PathBuf::from(format!("{root}\\Fonts\\{f}")));
            }
        }
    }
    v
}

fn current_os() -> Os {
    if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    }
}

/// 尝试加载 CJK 字体（顺序即优先级）。
pub async fn load_cjk_font() -> Option<Font> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("GAME_CJK_FONT") {
        candidates.push(PathBuf::from(p));
    }
    let windir = std::env::var("WINDIR").ok();
    candidates.extend(font_candidates(current_os(), windir.as_deref()));

    for path in candidates {
        if let Some(p) = path.to_str() {
            if let Ok(f) = load_ttf_font(p).await {
                return Some(f);
            }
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
    } else if def.is_anti_tank_turret() {
        if zh { "反坦克炮塔" } else { "Anti-Tank Turret" }
    } else if def.is_defense() {
        if zh { "机枪碉堡" } else { "Machine Gun Bunker" }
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
    } else if def.is_anti_tank_turret() {
        if zh { "炮塔" } else { "AT" }
    } else if def.is_defense() {
        if zh { "碉堡" } else { "BKR" }
    } else if def.category == ItemCategory::Infantry {
        if zh { "步兵" } else { "INF" }
    } else if def.category == ItemCategory::Vehicle {
        if zh { "坦克" } else { "VEH" }
    } else {
        if zh { "建筑" } else { "BLD" }
    }
}

// ---- 文案表（key, zh, en）------------------------------------------------

/// 所有界面文案真源。`test_all_keys_have_both_languages` 保证每项中英非空且键唯一。
pub const STRINGS: &[(&str, &str, &str)] = &[
    ("build", "建造", "BUILD"),
    ("def", "防御", "DEF"),
    ("unit", "单位", "UNIT"),
    ("infantry_tab", "步兵", "INF"),
    ("vehicle_tab", "载具", "VEH"),
    ("power", "电力", "POWER"),
    ("credits", "资金", "CREDITS"),
    ("hp", "生命", "HP"),
    ("ready", "就绪", "READY"),
    ("production", "生产", "PRODUCTION"),
    ("place", "待放置", "PLACE"),
    ("structure", "建筑", "STRUCTURE"),
    ("unit_one", "单位", "UNIT"),
    ("more", "更多", "MORE"),
    ("spectator", "旁观（只读）：指令输入已禁用", "SPECTATOR (read-only): command input disabled"),
    ("build_hint", "点击图标建造 / 训练", "[B] BUILD MENU (click item)"),
    ("menu_hint", "点击条目建造 / 训练", "BUILD MENU: click an item"),
    ("cancelled", "已取消放置", "placement cancelled"),
    // ---- 本地 AI（启动器配置 / 对局内面板）----
    ("my_seat", "我的席位", "MY SEAT"),
    ("me", "我自己", "MYSELF"),
    ("local_ai", "本地 AI", "LOCAL AI"),
    ("configure", "配置…", "CONFIG…"),
    ("ai_profiles", "档案", "PROFILE"),
    ("name", "名称", "NAME"),
    ("base_url", "地址", "BASE URL"),
    ("model", "模型", "MODEL"),
    ("api_key", "密钥", "API KEY"),
    ("remember_key", "记住密钥（勾选后需填名称，保存进列表）", "REMEMBER KEY (needs a name to save)"),
    ("cadence", "节奏", "CADENCE"),
    ("check", "检测", "TEST"),
    ("checking", "检测中…", "TESTING…"),
    ("not_checked", "未检测", "NOT TESTED"),
    ("not_configured", "未配置", "NOT CONFIGURED"),
    ("ready_badge", "已就绪", "READY"),
    ("check_failed", "检测失败", "TEST FAILED"),
    ("save", "保存", "SAVE"),
    ("delete", "删除", "DELETE"),
    ("ai_hint", "检测通过后才能开局；未检测时点「开始游戏」会自动检测一次。", "A passing test is required; START auto-tests if needed."),
    ("unsaved", "有未保存的改动：再按一次 Esc 丢弃", "UNSAVED CHANGES: press Esc again to discard"),
    ("need_fields", "请填写地址与模型", "FILL IN URL AND MODEL"),
    ("need_check", "请先检测", "TEST FIRST"),
    ("ai_panel", "本地 AI 决策", "LOCAL AI"),
    ("ai_dead", "AI 已掉线", "AI DISCONNECTED"),
    ("style", "代打风格", "STYLE"),
    ("full_mode", "全权", "FULL"),
    ("hybrid_mode", "指挥", "COMMANDER"),
    ("new_profile", "新建", "NEW"),
    ("paste", "粘贴", "PASTE"),
    ("paste_first", "先点一个输入框，再点「粘贴」", "click a field, then PASTE"),
    ("ai_panel_latest", "● 最新", "● LIVE"),
    ("ai_panel_hist", "↑ 历史（滚到底=最新）", "↑ HISTORY (bottom = live)"),
    ("ai_panel_empty", "（等待模型第一轮决策…）", "(waiting for the first decision…)"),
    ("ai_panel_scroll_hint", "滚轮滚动 · PgUp/PgDn 翻页", "wheel to scroll · PgUp/PgDn"),
    // ---- 平台 / 启动器 / 错误 ----
    ("python_not_found", "找不到 Python 3：请安装 Python 3，或设置环境变量 SHOWME_PYTHON 指向 python.exe", "Python 3 not found: install Python 3, or set SHOWME_PYTHON to python.exe"),
    ("launch_cancelled", "已取消", "cancelled"),
    ("err_wait_timeout", "等待超时", "wait timed out"),
    ("err_no_port", "找不到可用端口", "no free port available"),
    ("launch_cancelling", "正在取消…", "cancelling…"),
    ("launch_cancel", "取消", "CANCEL"),
    ("launch_title", "正在启动宿主与 AI…", "starting host & AI…"),
    ("stage_start_host", "启动宿主", "starting host"),
    ("stage_connect_host", "连接宿主", "connecting to host"),
    ("stage_start_ai", "启动 AI", "starting AI"),
    ("stage_first_frame", "等待首帧", "waiting for first frame"),
    ("window_launcher", "RA2-like RTS — 启动器", "RA2-like RTS — Launcher"),
    ("err_load_data", "装载数据表失败: {0}（--map 需要 <root>/maps/<name>.toml）", "failed to load data: {0} (--map expects <root>/maps/<name>.toml)"),
    ("err_map_not_utf8", "地图路径非 UTF-8", "map path is not UTF-8"),
    ("err_log_not_utf8", "日志路径非 UTF-8", "log path is not UTF-8"),
    ("err_meta_not_utf8", "meta 路径非 UTF-8", "meta path is not UTF-8"),
    ("err_ai_log_not_utf8", "AI 日志路径非 UTF-8", "AI log path is not UTF-8"),
    ("err_create_log_dir", "创建日志目录失败: {0}", "failed to create log directory: {0}"),
    ("err_create_ai_log_dir", "创建 AI 日志目录失败：{0}", "failed to create AI log directory: {0}"),
    ("err_tcp_host_not_found", "找不到 tcp_host：请先 `cargo build --release --workspace`（或用 scripts/play.sh）", "tcp_host not found: run `cargo build --release --workspace` first (or use scripts/play.sh)"),
    ("err_official_not_found", "找不到 official：请先 `cargo build --release --workspace`", "official not found: run `cargo build --release --workspace` first"),
    ("err_host_spawn", "启动 tcp_host 失败: {0}", "failed to start tcp_host: {0}"),
    ("err_python_spawn", "启动 Python 失败: {0}", "failed to start Python: {0}"),
    ("err_official_spawn", "启动 official 失败: {0}", "failed to start official: {0}"),
    ("err_child_exited", "子进程提前退出（{0}）", "child process exited early ({0})"),
    ("err_connect_host", "连接宿主失败: {0}", "failed to connect to host: {0}"),
    ("err_bot_start_failed", "对手 Bot 启动失败（{0}）", "opponent bot failed to start ({0})"),
    ("err_llm_bot_spawn", "启动本地 AI Bot 失败：{0}", "failed to start local AI bot: {0}"),
    ("bot_log_suffix", "；Bot 日志：{0}", "; bot log: {0}"),
    ("err_llm_watchdog", "本地 AI 在 20 秒内没有把对局推起来{0}", "local AI did not start the match within 20s{0}"),
    ("err_llm_child_exited", "子进程提前退出（{0}）：本地 AI 没连上宿主{1}", "child exited early ({0}): local AI did not connect{1}"),
    ("net_ai_exited", "进程已退出", "process exited"),
    // ---- LLM 档案 / 检测 ----
    ("name_empty", "名称不能为空", "name cannot be empty"),
    ("name_too_long", "名称最多 24 个字符", "name cannot exceed 24 characters"),
    ("name_ctrl", "名称不能包含控制字符", "name cannot contain control characters"),
    ("cfg_read_failed", "配置读取失败：{0}", "failed to read config: {0}"),
    ("cfg_read_failed_generic", "配置读取失败", "failed to read config"),
    ("cfg_version_unsupported", "配置版本不支持：{0}", "unsupported config version: {0}"),
    ("cfg_create_dir_failed", "创建配置目录失败：{0}", "failed to create config directory: {0}"),
    ("cfg_serialize_failed", "序列化配置失败：{0}", "failed to serialize config: {0}"),
    ("cfg_write_failed", "写配置失败：{0}", "failed to write config: {0}"),
    ("cfg_chmod_failed", "设置配置权限失败：{0}", "failed to set config permissions: {0}"),
    ("cfg_save_failed", "保存配置失败（{0}）：{1}", "failed to save config ({0}): {1}"),
    ("profiles_cap", "最多保存 {0} 份档案", "at most {0} profiles can be saved"),
    ("check_failed_flat", "检测失败：{0}", "test failed: {0}"),
    ("check_error_suffix", "{0}（{1}）", "{0} ({1})"),
    ("check_parse_failed", "检测输出无法解析", "unparseable test output"),
    ("check_spawn_failed", "启动检测失败：{0}", "failed to start test: {0}"),
    ("check_no_stdout", "检测子进程没有 stdout", "test subprocess has no stdout"),
    ("check_generic_fail", "检测失败", "test failed"),
    ("check_timeout", "检测超时", "test timed out"),
    ("check_timeout_hint", "端点没有在 25 秒内回应", "endpoint did not respond within 25s"),
    ("remember_key_off", "未勾选「记住密钥」：本局临时使用，不保存", "REMEMBER KEY is off: temporary, not saved"),
    ("profile_url_empty", "地址不能为空", "URL cannot be empty"),
    ("profile_model_empty", "模型名不能为空", "model name cannot be empty"),
    ("profile_saved", "已保存", "saved"),
    ("profile_nothing_delete", "没有可删除的档案", "no profile to delete"),
    // ---- 菜单 ----
    ("opp_official_ai", "官方 AI", "OFFICIAL AI"),
    ("opp_python_demo", "Python 示例", "PYTHON DEMO"),
    ("level_rookie", "新手", "ROOKIE"),
    ("level_weak", "弱", "WEAK"),
    ("level_medium", "中", "MEDIUM"),
    ("level_master", "大师", "MASTER"),
    ("mode_ffa5", "自由混战(5)", "FFA (5)"),
    ("seat_me", "我自己", "MYSELF"),
    ("seat_local_ai", "本地 AI", "LOCAL AI"),
    ("style_full", "全权", "FULL"),
    ("style_hybrid", "指挥", "COMMANDER"),
    ("menu_title", "红色警戒风格 · 单机 RTS", "RA2-LIKE · SINGLE PLAYER RTS"),
    ("menu_subtitle", "确定性引擎 · 外挂 AI · 等轴渲染 —— 选好配置，一键开局", "deterministic engine · external AI · isometric renderer"),
    ("menu_map", "地图", "MAP"),
    ("menu_random_map", "随机地图（每次随机生成）", "RANDOM MAP"),
    ("menu_mode", "模式", "MODE"),
    ("menu_seats_hint", "5 席 = 1 真人 + 4 AI", "5 seats = 1 human + 4 AI"),
    ("menu_opponent", "对手", "OPPONENT"),
    ("menu_official_x4", "官方 AI ×4", "OFFICIAL AI ×4"),
    ("menu_level", "等级 {0}", "LEVEL {0}"),
    ("menu_level_none", "等级 —", "LEVEL —"),
    ("menu_click_switch", "点一下切换", "click to switch"),
    ("menu_official_only", "仅官方 AI", "official AI only"),
    ("menu_style_hint_on", "全权=模型逐条指令；指挥=模型定战略+执行器", "full = commands / commander = intents + executor"),
    ("menu_style_hint_off", "仅本地 AI 可选", "local AI only"),
    ("menu_speed", "初始速度", "SPEED"),
    ("menu_speed_hint", "开局后可随时按 F2 改", "F2 in game"),
    ("menu_port", "端口", "PORT"),
    ("menu_port_auto", "127.0.0.1:自动（开局时分配）", "127.0.0.1:auto (assigned at launch)"),
    ("menu_log", "日志", "LOG"),
    ("menu_record", "录制对局", "RECORD"),
    ("menu_record_on", "开", "ON"),
    ("menu_record_off", "关", "OFF"),
    ("menu_log_off", "不保存对局文件", "no match files saved"),
    ("menu_log_placeholder", "out/matches/<时间>-seed<随机>.ndjson", "out/matches/<time>-seed<random>.ndjson"),
    ("menu_default_rules", "默认规则：兵营/车厂出单位 · 先生产后放置 · 施工中的建造厂不能下单", "default rules: barracks/war factory spawn units · build then place"),
    ("menu_start", "开始游戏", "START"),
    ("menu_replay", "回放对局", "REPLAY"),
    ("menu_quit", "退出", "QUIT"),
    ("replay_title", "回放对局", "REPLAY MATCH"),
    ("replay_loading", "加载对局中…", "Loading replay…"),
    ("replay_load_failed", "加载对局失败：{0}", "Failed to load replay: {0}"),
    ("replay_worker_died", "后台加载线程异常退出", "background loader exited unexpectedly"),
    ("replay_play_error", "回放中断：{0}", "Replay stopped: {0}"),
    ("replay_empty", "out/matches/ 里还没有对局文件", "No match files in out/matches/"),
    ("replay_import", "导入并回放", "Import & play"),
    ("replay_import_hint", "把对局文件放到 out/matches/，或粘贴/输入路径：", "Put match files in out/matches/, or paste/type a path:"),
    ("replay_path_placeholder", "out/matches/<...>.match.json", "out/matches/<...>.match.json"),
    ("replay_play", "播放", "Play"),
    ("replay_pause", "暂停", "Pause"),
    ("replay_step_back", "-1t", "-1t"),
    ("replay_step_fwd", "+1t", "+1t"),
    ("replay_exit", "退出回放", "Exit replay"),
    ("replay_interrupted", "未终局 / 录制中断", "Unfinished / interrupted recording"),
    ("replay_seat_eliminated", "席位已出局 / 未终局", "Seat eliminated / unfinished"),
    ("replay_pos", "tick {0} / {1}", "tick {0} / {1}"),
    ("replay_kind_bundle", "对局文件", "Match file"),
    ("replay_kind_log", "原始日志", "Raw log"),
    ("menu_bottom_hint", "Enter = 开始 · Esc = 退出 · 左键框选/点地 · 右键取消 · F2 设置", "Enter = start · Esc = quit · drag = select · right click = cancel · F2 settings"),
    ("menu_launch_failed", "启动失败：{0}", "launch failed: {0}"),
    ("menu_local_ai_1v1_only", "本地 AI 代打目前只支持 1v1（切回「我自己」，或把模式换回 1v1）", "LOCAL AI SUPPORTS 1V1 ONLY"),
    ("modal_title", "本地 AI 配置", "LOCAL AI SETUP"),
    ("modal_unsaved_profile", "（未保存）", "(unsaved)"),
    ("modal_cadence_value", "{0} 秒/次", "{0}s / turn"),
    ("modal_config_file", "配置文件", "CONFIG"),
    ("key_plaintext_hint", "密钥以明文保存在 {0}；更安全的做法是设置环境变量 LLM_API_KEY", "API key is stored in plain text at {0}; prefer setting LLM_API_KEY"),
    ("menu_load_rules_failed", "装载规则失败: {0}", "failed to load rules: {0}"),
    ("menu_gen_map_failed", "生成地图失败（请重试）: {0}", "failed to generate map (retry): {0}"),
    ("menu_write_map_failed", "写地图失败: {0}", "failed to write map: {0}"),
    // ---- 输入状态栏 ----
    ("status_repair_on", "维修中（按修复量扣款）", "repairing (billed by amount)"),
    ("status_repair_off", "已取消维修", "repair cancelled"),
    ("status_sell", "出售建筑（退 50% 折价）", "selling building (50% refund)"),
    ("status_speed", "游戏速度 {0}×", "game speed {0}×"),
    ("status_place_prompt", "建筑完工：左键选择位置放置（右键/Esc 取消）", "construction complete: left click to place (right click/Esc cancels)"),
    ("status_build_menu_open", "建造菜单：点击条目", "BUILD MENU: click an item"),
    ("status_build_menu_closed", "关闭建造菜单", "build menu closed"),
    ("status_selection_cleared", "已取消选中", "selection cleared"),
    ("status_cleared", "已清空选中", "cleared"),
    ("status_settings_hint", "设置：Esc/F2 关闭 · 可退出游戏", "SETTINGS: Esc/F2 closes · quit available"),
    ("status_resign", "已发送投降（F10）", "resign sent (F10)"),
    ("status_group_sel", "编队 {0}：{1} 个单位", "group {0}: {1} units"),
    ("status_group_set", "编队 {0} 已设（{1} 个单位）", "group {0} set ({1} units)"),
    ("status_place_sent", "已发送放置：item {0} @ ({1}, {2})（被拒会保留预览，Esc 取消）", "place sent: item {0} @ ({1}, {2}) (kept on reject, Esc cancels)"),
    ("status_place_invalid", "位置非法（红框）：item {0} @ ({1}, {2})", "invalid position (red): item {0} @ ({1}, {2})"),
    ("status_primary_producer", "已设为主生产建筑（后续单位从这里出兵）", "primary producer set"),
    ("status_selected_same", "已选中 {0} 个同类单位", "selected {0} same-kind units"),
    ("status_selected", "已选 {0}", "selected {0}"),
    ("status_selected_units", "已选 {0} 个单位", "selected {0} units"),
    ("status_attack", "攻击 {0}", "attack {0}"),
    ("status_miner_go", "矿车前往 ({0}, {1}) 采矿", "miner heading to ({0}, {1}) to mine"),
    ("status_move_to", "移动到 ({0}, {1})", "move to ({0}, {1})"),
    ("status_move_units", "移动 {0} 个单位到 ({1}, {2})", "move {0} units to ({1}, {2})"),
    ("status_place_canceled", "已取消放置（点建造栏图标可重新进入）", "placement cancelled (click sidebar icon to re-enter)"),
    ("status_cancel_production", "取消生产（按剩余进度退款）", "cancel production (refund by remaining progress)"),
    ("status_place_pick", "左键选择位置放置（右键/Esc 取消）", "left click to place (right click/Esc cancels)"),
    ("status_place_first", "先放置已完工建筑（右键/Esc 取消）", "place the finished building first (right click/Esc cancels)"),
    ("status_build_started", "建造 {0}（${1}）：完工后选择位置", "build {0} (${1}): choose a location when done"),
    ("status_train_item", "训练 {0}（${1}）", "train item {0} (${1})"),
    ("status_stop_units", "停止 {0} 个单位", "stop {0} units"),
    ("status_selected_combat", "已选 {0} 个作战单位", "selected {0} combat units"),
    ("status_no_deployable", "没有可部署的单位（基地车）", "no deployable unit selected (MCV)"),
    ("status_deploy", "部署 {0} 个单位", "deploy {0} units"),
    ("status_not_buildable", "不可建造：{0}", "cannot build: {0}"),
    ("status_toggle", "{0}：{1}", "{0}: {1}"),
    ("status_quit_confirm", "再点一次「退出游戏」确认", "click QUIT GAME again to confirm"),
    // ---- 侧栏 / 设置 / 渲染 ----
    ("power_idle", "无负载", "IDLE"),
    ("power_low", "缺电", "LOW POWER"),
    ("power_tight", "电力紧张", "TIGHT"),
    ("power_ok", "电力充足", "OK"),
    ("unknown_item", "未知条目", "unknown item"),
    ("cannot_produce", "不可生产", "cannot produce"),
    ("waiting_obs", "等待观察", "waiting for observation"),
    ("conyard_under_construction", "建造厂施工中", "construction yard building"),
    ("missing_producer", "缺少生产建筑", "missing producer"),
    ("missing_required_building", "缺少前置建筑（需要兵营）", "missing required building (Barracks)"),
    ("already_building", "已在建造", "already building"),
    ("queue_full", "队列已满", "queue full"),
    ("ready_to_place", "可放置", "READY"),
    ("tab_empty", "本类暂无条目", "nothing in this tab yet"),
    ("seat_tag", "（席位 {0}）", " (SEAT {0})"),
    ("repair", "维修", "REPAIR"),
    ("stop_repair", "取消维修", "STOP REPAIR"),
    ("sell", "出售", "SELL"),
    ("constructing_pct", "施工中 {0}%", "BUILDING {0}%"),
    ("zoom_far", "远", "FAR"),
    ("zoom_std", "标准", "STD"),
    ("zoom_near", "近", "NEAR"),
    ("zoom_close", "很近", "CLOSE"),
    ("settings_button", "设置 · 游戏速度  [F2]", "SETTINGS · GAME SPEED [F2]"),
    ("on", "开", "ON"),
    ("off", "关", "OFF"),
    ("tab_game", "游戏", "GAME"),
    ("tab_audio", "音频", "AUDIO"),
    ("game_speed", "游戏速度", "GAME SPEED"),
    ("zoom", "缩放", "ZOOM"),
    ("speed_hint_ui", "更快 = 生产 / 移动 / 战斗整体按倍数推进（全场同一倍速）", "Faster = production / movement / combat all advance faster"),
    ("quit_confirm", "再次点击确认退出", "CLICK AGAIN TO QUIT"),
    ("quit_game", "退出游戏", "QUIT GAME"),
    ("master_sfx", "总音效", "MASTER SFX"),
    ("build_sfx", "建造音效（默认关）", "BUILD SFX (default off)"),
    ("eva_voice", "EVA 播报", "EVA VOICE"),
    ("audio_hint", "改动立即生效；建造音默认关闭（生产推进时不再播提示音）", "changes apply immediately; build sound is off by default"),
    ("settings_close_hint", "点击框外 / F2 / Esc 关闭", "click outside / F2 / Esc to close"),
    ("render_hover_tip", "{0}  {1} {2}/{3}  席位 {4}", "{0}  {1} {2}/{3}  seat {4}"),
];

/// 单条 UI 文案（键 → 当前语言；未知键原样返回）。
pub fn ui(lang: Lang, key: &'static str) -> &'static str {
    let zh = lang.zh();
    for (k, z, e) in STRINGS {
        if *k == key {
            return if zh { z } else { e };
        }
    }
    key
}

/// 进程当前语言的文案。
pub fn t(key: &'static str) -> &'static str {
    ui(cur(), key)
}

/// 按 `{0}` / `{1}`… 替换模板占位符（也兼容 `{}` 顺序占位）。
pub fn fmt_lang(lang: Lang, key: &'static str, args: &[&str]) -> String {
    let tmpl = ui(lang, key);
    let mut out = String::with_capacity(tmpl.len() + 16);
    let bytes = tmpl.as_bytes();
    let mut i = 0usize;
    let mut next_seq = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel) = tmpl[i + 1..].find('}') {
                let inner = &tmpl[i + 1..i + 1 + rel];
                let end = i + 1 + rel + 1;
                if inner.is_empty() {
                    if let Some(a) = args.get(next_seq) {
                        out.push_str(a);
                        next_seq += 1;
                    } else {
                        out.push_str("{}");
                    }
                    i = end;
                    continue;
                }
                if let Ok(n) = inner.parse::<usize>() {
                    if let Some(a) = args.get(n) {
                        out.push_str(a);
                    } else {
                        out.push_str(&tmpl[i..end]);
                    }
                    i = end;
                    continue;
                }
            }
        }
        let ch = tmpl[i..].chars().next().unwrap_or('?');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 进程当前语言的模板替换。
pub fn fmt(key: &'static str, args: &[&str]) -> String {
    fmt_lang(cur(), key, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_keys_have_both_languages() {
        let mut seen = std::collections::BTreeSet::new();
        for (k, zh, en) in STRINGS {
            assert!(!k.is_empty(), "empty key");
            assert!(!zh.trim().is_empty(), "key {k} missing zh");
            assert!(!en.trim().is_empty(), "key {k} missing en");
            assert!(seen.insert(*k), "duplicate key {k}");
        }
    }

    #[test]
    fn test_ui_unknown_key_returns_key() {
        assert_eq!(ui(Lang::Zh, "no_such_key_xyz"), "no_such_key_xyz");
        assert_eq!(ui(Lang::En, "no_such_key_xyz"), "no_such_key_xyz");
    }

    #[test]
    fn test_fmt_substitutes_placeholders() {
        assert_eq!(fmt_lang(Lang::Zh, "menu_level", &["新手"]), "等级 新手");
        assert_eq!(fmt_lang(Lang::En, "menu_level", &["ROOKIE"]), "LEVEL ROOKIE");
        assert_eq!(fmt_lang(Lang::En, "menu_launch_failed", &["oops"]), "launch failed: oops");
    }

    #[test]
    fn test_font_candidates_include_windows() {
        let c = font_candidates(Os::Windows, Some("C:\\WIN"));
        assert!(c.contains(&PathBuf::from("C:\\WIN\\Fonts\\simhei.ttf")));
        assert!(c.contains(&PathBuf::from("C:\\WIN\\Fonts\\msyh.ttc")));
        assert!(c.contains(&PathBuf::from("C:\\WIN\\Fonts\\msyhbd.ttc")));
        assert!(c.contains(&PathBuf::from("C:\\WIN\\Fonts\\simsun.ttc")));
        // simhei.ttf 排在 Windows 候选最前（.ttc 支持不确定的保守顺序）
        let first_win = c.iter().position(|p| p.to_string_lossy().contains("Fonts")).unwrap();
        assert_eq!(c[first_win], PathBuf::from("C:\\WIN\\Fonts\\simhei.ttf"));
        // 默认 WINDIR 兜底 C:\Windows
        let d = font_candidates(Os::Windows, None);
        assert!(d.contains(&PathBuf::from("C:\\Windows\\Fonts\\simhei.ttf")));
        // Mac 候选不混入 Windows 字体
        let m = font_candidates(Os::Mac, Some("C:\\WIN"));
        assert!(m.iter().all(|p| !p.to_string_lossy().contains("WIN\\Fonts")));
    }
}

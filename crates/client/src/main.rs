//! 客户端入口：macroquad 顶视薄客户端（**零模拟逻辑**）。
//!
//! # 语义契约
//!
//! - **权威状态全部来自引擎回包**：`--connect <host:port>` 走 [`bot_sdk::connect`]
//!   TCP 连宿主（与 echo_bot 同握手逐字段校验）；`--embedded` 走
//!   [`bot_sdk::connect_memory`] + 宿主线程（无宿主调试用——宿主线程跑的是
//!   `engine` 权威模拟，不属于客户端模拟逻辑）。观察帧 → `input`（纯输入映射）
//!   → `render`（薄绘制），客户端不做任何本地推演；预测只改渲染层。
//! - **指令**：[`protocol::PlayerCommand`] 按 Task 13 协议构造——`seq` 从 1 起
//!   严格递增、单位类指令带 `units` 选择集、`tick` 跟随最近观察（对齐提示字段，
//!   引擎判定不读它）。
//! - **旁观只读**：`--spectate` 席位（[`protocol::Role::Spectator`]）客户端隐藏
//!   /禁用指令输入，永不发指令（双保险其二在引擎 `Session::check_submit`）。
//! - `--demo`：冒烟自检脚本（合成输入走**同一条** `input::on_event` 路径，
//!   逐步打印 trace、关键画面停留后自动退出），仅供实现者自检，不进玩法。

mod art;
mod audio;
mod hud_input;
mod input;
mod launcher;
mod l10n;
mod menu;
mod obs_cache;
mod platform;
mod render;
mod replay;
mod replay_picker;
mod sprites;
mod sprites_meta;
mod terrain;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use macroquad::prelude::*;

use bot_sdk::{connect, connect_memory, Connection};
use engine::ruleset::Ruleset;
use engine::{
    load_data, EndState, Engine, EngineConfig, HeadlessBot, MapData, Session, TeamAssignment,
    ENGINE_VERSION,
};
use protocol::{
    EndStateView, EntityView, Handshake, Observation, OutcomeView, PlayerCommand, PlayerId,
    ReasonView, Role, VerdictView, COORD_SCALE, HP_SCALE, MONEY_SCALE,
};

mod llm;

use input::{Camera, Ev, UiState, View};
use render::Scene;

/// 终局帧线格式 → 引擎 `EndState`（渲染层只读展示；客户端零模拟逻辑）。
fn end_from_wire(wire: &EndStateView) -> EndState {
    use engine::{Outcome, PlayerResult, Reason, Verdict};

    let outcome = match wire.outcome {
        OutcomeView::Winner(slot) => Outcome::Winner(slot),
        OutcomeView::Draw => Outcome::Draw,
    };
    let detail = wire
        .detail
        .iter()
        .map(|(slot, r)| {
            let verdict = match r.verdict {
                VerdictView::Win => Verdict::Win,
                VerdictView::Lose => Verdict::Lose,
                VerdictView::Draw => Verdict::Draw,
            };
            let reason = match r.reason {
                ReasonView::Rout => Reason::Rout,
                ReasonView::Timeout => Reason::Timeout,
                ReasonView::Resign => Reason::Resign,
                ReasonView::Disconnect => Reason::Disconnect,
            };
            (*slot, PlayerResult { verdict, reason })
        })
        .collect();
    EndState { outcome, detail }
}

/// 客户端配置（命令行）。
#[derive(Clone)]
pub(crate) struct Cfg {
    /// TCP 宿主地址（`None` = `--embedded` 内嵌宿主）。
    pub(crate) connect_addr: Option<String>,
    /// 显式 `--embedded`（内嵌宿主）。
    pub(crate) embedded: bool,
    /// 启动器菜单模式（无参数时的默认行为）。
    pub(crate) menu: bool,
    /// `--quick`：跳过菜单，用默认配置直接开局（第一张地图 / 官方 AI / 随机种子 / 1×）。
    pub(crate) quick: bool,
    /// 初始游戏速度（千分比）：启动器把它同时传给宿主 `--speed` 与 UI 显示。
    pub(crate) initial_speed_permille: u64,
    /// 地图 TOML（同数据根 `factions/first.toml` 装规则表）。
    pub(crate) map: PathBuf,
    /// 席位。
    pub(crate) slot: PlayerId,
    /// 队伍映射（比赛配置；空 = 按地图席位数 FFA）。
    pub(crate) teams: TeamAssignment,
    /// 旁观（只读）。
    pub(crate) spectator: bool,
    /// 内嵌宿主种子。
    pub(crate) seed: u64,
    /// 内嵌宿主 echo 对手席位数。
    pub(crate) echo_bots: u8,
    /// 冒烟自检脚本。
    pub(crate) demo: bool,
    /// 冒烟截图目录（`--shot-dir`：关键画面状态渲染到 RT 存 BMP；缺省关闭）。
    pub(crate) shot_dir: Option<PathBuf>,
    /// 冒烟基准模式（`--demo --bench`：固定时间线跑满 10 秒后打印帧时间统计）。
    pub(crate) bench: bool,
    /// 精灵校验图目录（`--sprite-sheet`：把烘焙精灵画成接触表后退出）。
    pub(crate) sprite_sheet: Option<PathBuf>,
    /// 本地 AI 代打的本局参数（`None` = 我自己玩）。
    pub(crate) llm: Option<menu::LlmLaunch>,
    /// 旁观时侧栏显示哪一席的经济（本地 AI 模式 = AI 席位；`None` = 列表第一席）。
    pub(crate) economy_seat: Option<PlayerId>,
    /// 回放模式：直接打开的对局文件路径（`--replay <file>` / 菜单选择）。
    pub(crate) replay: Option<PathBuf>,
}

fn usage() -> &'static str {
    "用法: client                       # 无参数 = 启动器菜单（选地图/对手/种子/速度，一键开局）\n\
     \tclient [--connect <host:port> | --embedded] [--map <map.toml>] [--slot <u8>]\n\
     \t[--spectate] [--teams 0,1,1,1,1] [--seed <u64>] [--echo-bots <n>] [--demo] [--shot-dir <dir>] [--bench]\n\
     \t[--sprite-sheet <dir>] [--replay <file.match.json|file.ndjson>]\n\
     \t--connect 走 TCP 连宿主；--embedded 内嵌宿主（调试用）；--quick 跳过菜单直接开局；--replay 直接打开对局文件回放。\n\
     \t键位: 左键拖拽=框选 左键点地=移动/攻击 右键=取消选中 B=建造菜单 D=部署 Esc=取消/设置 F10=投降\n\
     \t\tCtrl+1..9=设编队 1..9=选编队 方向键=平移 滚轮=缩放 小地图点击=跳转"
}

fn parse_args() -> Result<Cfg, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_args_from(&args)
}

fn parse_args_from(args: &[String]) -> Result<Cfg, String> {
    let mut cfg = Cfg {
        connect_addr: None,
        embedded: false,
        menu: false,
        quick: false,
        initial_speed_permille: 1000,
        map: PathBuf::from("data/maps/duel_64.toml"),
        slot: 0,
        teams: TeamAssignment::default(),
        spectator: false,
        seed: 1,
        echo_bots: 1,
        demo: false,
        shot_dir: None,
        bench: false,
        sprite_sheet: None,
        llm: None,
        economy_seat: None,
        replay: None,
    };
    let mut slot_set = false;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            // 布尔旗标：不吃参数值，指针前进 1。
            "--embedded" => {
                cfg.connect_addr = None;
                cfg.embedded = true;
                i += 1;
            }
            "--spectate" => {
                cfg.spectator = true;
                i += 1;
            }
            "--teams" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| "--teams 缺参数值".to_string())?;
                cfg.teams = TeamAssignment::from_csv(v)
                    .map_err(|e| format!("--teams 非法: {e}"))?;
                i += 2;
            }
            "--demo" => {
                cfg.demo = true;
                i += 1;
            }
            "--bench" => {
                cfg.bench = true;
                i += 1;
            }
            "--quick" => {
                cfg.quick = true;
                i += 1;
            }
            // 值旗标：指针前进 2。
            "--connect" | "--map" | "--slot" | "--seed" | "--echo-bots" | "--shot-dir"
            | "--sprite-sheet" | "--replay" => {
                let v = args
                    .get(i + 1)
                    .cloned()
                    .ok_or_else(|| format!("{flag} 缺参数值"))?;
                match flag {
                    "--connect" => cfg.connect_addr = Some(v),
                    "--map" => cfg.map = PathBuf::from(v),
                    "--slot" => {
                        cfg.slot = v.parse::<u8>().map_err(|_| format!("--slot 需要 u8: {v}"))?;
                        slot_set = true;
                    }
                    "--seed" => {
                        cfg.seed = v.parse::<u64>().map_err(|_| format!("--seed 需要 u64: {v}"))?
                    }
                    "--shot-dir" => cfg.shot_dir = Some(PathBuf::from(v)),
                    "--sprite-sheet" => cfg.sprite_sheet = Some(PathBuf::from(v)),
                    "--replay" => cfg.replay = Some(PathBuf::from(v)),
                    _ => {
                        cfg.echo_bots =
                            v.parse::<u8>().map_err(|_| format!("--echo-bots 需要 u8: {v}"))?
                    }
                }
                i += 2;
            }
            other => return Err(format!("未知旗标或缺参数值: {other}")),
        }
    }
    if cfg.replay.is_some() {
        cfg.spectator = true;
    }
    // 旁观缺省席位（避免与参赛席位 0/1 撞号）。
    if cfg.spectator && !slot_set {
        cfg.slot = menu::SPECTATOR_SLOT;
    }
    // 无参数（既没 --connect 也没 --embedded/--demo/--replay）= 启动器菜单。
    cfg.menu = cfg.connect_addr.is_none()
        && !cfg.embedded
        && !cfg.demo
        && cfg.sprite_sheet.is_none()
        && cfg.replay.is_none();
    Ok(cfg)
}

/// 客户端网络面：观察帧（最新帧覆盖）、终局、断线标记、指令通道。
pub(crate) struct Net {
    /// 本地 AI Bot 的 stdout 摘要（最近若干行）。
    pub(crate) ai_lines: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// Bot 掉线原因（`Some` = 已掉线）。
    pub(crate) ai_dead: Arc<Mutex<Option<String>>>,
    /// Bot 每轮发来的「当前建造/生产状态」（`[Q] …` 行）。
    pub(crate) ai_status: Arc<Mutex<Option<String>>>,
    pub(crate) obs: Arc<Mutex<Option<Observation>>>,
    pub(crate) end: Arc<Mutex<Option<EndState>>>,
    pub(crate) closed: Arc<AtomicBool>,
    pub(crate) cmd_tx: Sender<PlayerCommand>,
    /// 启动器拉起的子进程守卫（宿主 / 对手 Bot）：Drop 时统一回收。
    pub(crate) guard: launcher::ChildGuard,
}

pub(crate) fn trace(msg: &str) {
    println!("[client] {msg}");
}

/// 自绘光标的前提：**窗口是前台 app 且指针在窗口内容区内**。
/// 否则必须把系统光标还回去——miniquad 的 `show_mouse(false)` 是全局
/// `NSCursor hide`，不管指针在哪都会把系统光标藏掉（连别的 app 都看不见）。
#[cfg(target_os = "macos")]
fn pointer_in_window() -> bool {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return true;
        }
        let active: bool = msg_send![app, isActive];
        if !active {
            return false; // 用户在别的 app（或尚未点回本窗口）
        }
        let win: *mut Object = msg_send![app, keyWindow];
        if win.is_null() {
            return false;
        }
        let frame: CGRect = msg_send![win, frame];
        let loc: CGPoint = msg_send![class!(NSEvent), mouseLocation]; // 屏幕坐标（原点左下）
        loc.x >= frame.origin.x
            && loc.x < frame.origin.x + frame.size.width
            && loc.y >= frame.origin.y
            && loc.y < frame.origin.y + frame.size.height
    }
}

/// 非 macOS：没有全局隐藏系统光标的问题，按指针是否在窗口内判断即可。
#[cfg(not(target_os = "macos"))]
fn pointer_in_window() -> bool {
    let (x, y) = mouse_position();
    let (w, h) = (screen_width(), screen_height());
    x >= 0.0 && y >= 0.0 && x < w && y < h
}

/// 工作目录兜底：双击/从别处启动时也能找到 `data/` 与同目录二进制
/// （从可执行文件路径向上找 `data/maps`）。
fn ensure_project_root() {
    if std::path::Path::new("data/maps").is_dir() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1) {
            if anc.join("data/maps").is_dir() {
                let _ = std::env::set_current_dir(anc);
                return;
            }
        }
    }
}

fn main() -> ExitCode {
    ensure_project_root();
    launcher::install_panic_hook();
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("client: {e}\n{}", usage());
            return ExitCode::FAILURE;
        }
    };
    let mut conf = Conf {
        window_title: if cfg.menu {
            l10n::t("window_launcher").to_string()
        } else {
            format!("RA2-like RTS — thin client (seat {})", cfg.slot)
        },
        window_width: 1280,
        window_height: 720,
        high_dpi: true,
        ..Default::default()
    };
    // 4× MSAA：地物边缘在亚像素平移下保持平滑（否则要么锯齿闪烁、要么
    // 整像素对齐产生 1px 跳动，看起来像矿田在「涨缩」）。
    conf.sample_count = 4;
    macroquad::Window::from_config(conf, app(cfg));
    ExitCode::SUCCESS
}

/// 窗口根任务：菜单模式（默认）先配好开局，再进游戏循环；显式模式直接开局。
async fn app(mut cfg: Cfg) {
    // 地形是一整张顶点着色网格（一次 draw call）：默认批次上限 10000 顶点 / 5000
    // 索引会把它截断，这里放大（u16 索引 ⇒ 顶点数仍 < 65536）。
    macroquad::window::gl_set_drawcall_buffer_capacity(65_536, 262_144);
    let cjk_font = l10n::load_cjk_font().await;
    let lang = l10n::Lang::pick(cjk_font.is_some());
    l10n::set_lang(lang);

    // 资产校验模式：把烘焙精灵画成接触表存 BMP 后退出（不需要连接宿主）。
    if let Some(dir) = &cfg.sprite_sheet {
        let sprites = sprites::Sprites::load();
        save_sprite_sheet(dir, sprites.as_ref());
        return;
    }

    if let Some(path) = cfg.replay.clone() {
        if let Err(e) = run_replay_path(path, &cfg, cjk_font.clone(), lang).await {
            eprintln!("client: {e}");
        }
        return;
    }

    if cfg.menu {
        // 启动器：菜单 → 拉宿主/对手 → 连接 → 进游戏 / 打开回放。失败回到菜单（带错误提示）。
        let mut err: Option<String> = None;
        // `--quick`：先试一次默认配置（失败则回菜单让用户改）。
        let mut pending: Option<menu::MenuAction> =
            cfg.quick.then(|| menu::MenuAction::Play(menu::default_launch()));
        loop {
            let action = match pending.take() {
                Some(a) => a,
                None => match menu::run(cjk_font.as_ref(), lang, err.take()).await {
                    Some(a) => a,
                    None => return,
                },
            };
            match action {
                menu::MenuAction::Play(launch) => {
                    match run_launch_screen(launch, cjk_font.as_ref(), lang).await {
                        Ok((cfg, map, rules, net)) => {
                            run(cfg, map, rules, net, cjk_font, lang, None).await;
                            return;
                        }
                        Err(e) => {
                            eprintln!("client: {e}");
                            err = Some(e);
                        }
                    }
                }
                menu::MenuAction::Replay(path) => {
                    match run_replay_path(path, &cfg, cjk_font.clone(), lang).await {
                        Ok(()) => return,
                        Err(e) => {
                            eprintln!("client: {e}");
                            err = Some(e);
                        }
                    }
                }
            }
        }
    }

    // 显式模式（--connect / --embedded / --demo）：行为与以前一致。
    let (map, rules) = match load_data(&cfg.map) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("client: 装载数据表失败: {e}\n（--map 期望 <root>/maps/<name>.toml，同数据根 factions/first.toml）");
            return;
        }
    };
    trace(&format!(
        "数据表: map {}x{} ruleset {} 条目; 角色 {}; 席位 {}",
        map.w,
        map.h,
        rules.items.len(),
        if cfg.spectator { "Spectator（只读）" } else { "Player" },
        cfg.slot
    ));

    // 队伍：手动 `--teams` 优先；否则按地图席位数 FFA。
    let seats = map
        .initial
        .iter()
        .map(|e| e.owner)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    if cfg.teams.is_empty() {
        cfg.teams = TeamAssignment::ffa(seats);
    }

    // 握手（TCP 模式与 echo_bot 同口径；内嵌模式仅作显示）。
    let hs = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        teams: cfg.teams.as_slice().to_vec(),
        slot: cfg.slot,
        role: if cfg.spectator { Role::Spectator } else { Role::Player },
    };

    let net = match &cfg.connect_addr {
        Some(addr) => match spawn_tcp(addr, &hs) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("client: 连接宿主失败: {e}");
                return;
            }
        },
        None => match spawn_embedded(&cfg, &map, &rules) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("client: 内嵌宿主启动失败: {e}");
                return;
            }
        },
    };

    run(cfg, map, rules, net, cjk_font, lang, None).await;
}

/// 读取当前规则表并打开对局文件（阻塞；在后台线程里跑）。
fn load_replay_offline(path: &std::path::Path) -> Result<engine::ReplayMatch, String> {
    let rules_text = std::fs::read_to_string("data/factions/first.toml")
        .map_err(|e| l10n::fmt("replay_load_failed", &[&e.to_string()]))?;
    let rules = Ruleset::from_toml(&rules_text)
        .map_err(|e| l10n::fmt("replay_load_failed", &[&e.to_string()]))?;
    engine::replay::open_replay(path, &rules, std::path::Path::new("data/maps"))
        .map_err(|e| l10n::fmt("replay_load_failed", &[&e.to_string()]))
}

/// 加载后台线程异常退出时的可读错误（按当前语言格式化）。
fn replay_worker_died_msg(lang: l10n::Lang) -> String {
    l10n::fmt_lang(
        lang,
        "replay_load_failed",
        &[l10n::ui(lang, "replay_worker_died")],
    )
}

/// 回放加载画面（预校验在后台线程；失败返回错误给菜单/CLI）。
async fn run_replay_load_screen(
    path: PathBuf,
    font: Option<&Font>,
    lang: l10n::Lang,
) -> Result<engine::ReplayMatch, String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(load_replay_offline(&path));
    });
    loop {
        let (sw, sh) = (screen_width(), screen_height());
        let pressed = is_mouse_button_pressed(MouseButton::Left);
        let (mx, my) = mouse_position();
        clear_background(art::c(0x0b0d10));
        let label = l10n::ui(lang, "replay_loading");
        let tw = l10n::measure(font, label, 22.0);
        l10n::text(font, label, (sw - tw.width) / 2.0, sh / 2.0 - 10.0, 22.0, art::c(0xc8d2dc));
        let btn = (sw / 2.0 - 70.0, sh / 2.0 + 30.0, 140.0, 38.0);
        let hover = mx >= btn.0 && mx <= btn.0 + btn.2 && my >= btn.1 && my <= btn.1 + btn.3;
        draw_rectangle(btn.0, btn.1, btn.2, btn.3, art::c(if hover { 0x2a323c } else { 0x14181c }));
        draw_rectangle_lines(btn.0, btn.1, btn.2, btn.3, 1.0, art::c(0x46505c));
        let cancel = l10n::ui(lang, "launch_cancel");
        let cw = l10n::measure(font, cancel, 16.0);
        l10n::text(font, cancel, btn.0 + (btn.2 - cw.width) / 2.0, btn.1 + 25.0, 16.0, art::c(0xc8d2dc));
        if pressed && hover {
            return Err(l10n::t("launch_cancelled").to_string());
        }
        match rx.try_recv() {
            Ok(res) => return res,
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(replay_worker_died_msg(lang))
            }
        }
        next_frame().await;
    }
}

/// 空网络面（回放不启动子进程；Game 只消费我们注入的 obs/end）。
fn replay_net() -> Net {
    let (cmd_tx, _cmd_rx) = mpsc::channel();
    Net {
        ai_lines: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        ai_dead: Arc::new(Mutex::new(None)),
        ai_status: Arc::new(Mutex::new(None)),
        obs: Arc::new(Mutex::new(None)),
        end: Arc::new(Mutex::new(None)),
        closed: Arc::new(AtomicBool::new(false)),
        cmd_tx,
        guard: launcher::ChildGuard::new(),
    }
}

/// 加载并进入回放模式（菜单/CLI 共用）。
async fn run_replay_path(
    path: PathBuf,
    base_cfg: &Cfg,
    font: Option<Font>,
    lang: l10n::Lang,
) -> Result<(), String> {
    let loaded = run_replay_load_screen(path.clone(), font.as_ref(), lang).await?;
    let map = loaded.map.clone();
    let rules = loaded.rules.clone();
    let teams = loaded.teams.clone();
    let ui = replay::ReplayUi::new(loaded)
        .map_err(|e| l10n::fmt("replay_load_failed", &[&e.to_string()]))?;
    let mut cfg = base_cfg.clone();
    cfg.menu = false;
    cfg.spectator = true;
    cfg.slot = menu::SPECTATOR_SLOT;
    cfg.teams = teams;
    cfg.llm = None;
    cfg.economy_seat = None;
    cfg.sprite_sheet = None;
    cfg.demo = false;
    cfg.bench = false;
    cfg.connect_addr = None;
    cfg.replay = Some(path);
    let net = replay_net();
    run(cfg, map, rules, net, font, lang, Some(ui)).await;
    Ok(())
}

/// 开局启动画面：后台线程跑启动流程，每帧显示阶段进度与「取消」按钮。
async fn run_launch_screen(
    launch: menu::Launch,
    font: Option<&Font>,
    lang: l10n::Lang,
) -> Result<(Cfg, MapData, Ruleset, Net), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let rx = launcher::spawn_launch(launch, cancel.clone());
    let mut stage: &'static str = l10n::t("launch_title");
    let mut result: Option<Result<(Cfg, MapData, Ruleset, Net), String>> = None;
    loop {
        let (sw, sh) = (screen_width(), screen_height());
        let (mx, my) = mouse_position();
        let pressed = is_mouse_button_pressed(MouseButton::Left);
        clear_background(art::c(0x0b0d10));
        let tw = l10n::measure(font, stage, 22.0);
        l10n::text(font, stage, (sw - tw.width) / 2.0, sh / 2.0 - 10.0, 22.0, art::c(0xc8d2dc));
        let btn = (sw / 2.0 - 70.0, sh / 2.0 + 30.0, 140.0, 38.0);
        let hover = mx >= btn.0 && mx <= btn.0 + btn.2 && my >= btn.1 && my <= btn.1 + btn.3;
        draw_rectangle(btn.0, btn.1, btn.2, btn.3, art::c(if hover { 0x2a323c } else { 0x14181c }));
        draw_rectangle_lines(btn.0, btn.1, btn.2, btn.3, 1.0, art::c(0x46505c));
        let label = l10n::ui(lang, "launch_cancel");
        let lw = l10n::measure(font, label, 16.0);
        l10n::text(
            font,
            label,
            btn.0 + (btn.2 - lw.width) / 2.0,
            btn.1 + 25.0,
            16.0,
            art::c(0xc8d2dc),
        );
        if pressed && hover {
            cancel.store(true, Ordering::SeqCst);
            stage = l10n::t("launch_cancelling");
        }
        while let Ok(msg) = rx.try_recv() {
            match msg {
                launcher::LaunchMsg::Stage(s) => stage = s,
                launcher::LaunchMsg::Done(r) => {
                    result = Some(r);
                    break;
                }
            }
        }
        if result.is_some() {
            break;
        }
        next_frame().await;
    }
    result.expect("launch result")
}

/// TCP 连宿主（真实 socket；I/O 线程独占 [`Connection`]，指令走通道）。
fn spawn_tcp(addr: &str, hs: &Handshake) -> Result<Net, String> {
    let conn = connect(addr, hs).map_err(|e| e.to_string())?;
    trace(&format!("TCP 已连接 {addr}（握手逐字段校验通过）"));
    Ok(spawn_io(conn))
}

/// 内嵌宿主（`--embedded`）：本进程跑 `engine` 权威模拟 + 20 Hz 节拍线程；
/// 人类席位走 [`connect_memory`]（与 TCP 同一套 [`Connection`] API），
/// 对手席位为 echo Bot 占位（官方 Bot 在后续任务接管）。
fn spawn_embedded(cfg: &Cfg, map: &MapData, rules: &Ruleset) -> Result<Net, String> {
    let mut engine = Engine::new_with_teams(
        EngineConfig::default(),
        cfg.seed,
        map.clone(),
        rules.clone(),
        cfg.teams.clone(),
    )
    .map_err(|e| format!("Engine::new: {e:?}"))?;
    let my_session = if cfg.spectator {
        Session::spectator(cfg.slot)
    } else {
        Session::human_player(cfg.slot)
    };
    let mut conn = connect_memory(&mut engine, my_session.clone()).map_err(|e| e.to_string())?;

    // echo 对手席位（跳过本客户端席位号）。
    let mut echo: Vec<(Session, bot_sdk::EchoBot)> = Vec::new();
    for slot in (0u8..=7).filter(|s| *s != cfg.slot).take(cfg.echo_bots as usize) {
        let s = Session::bot_player(slot);
        engine.attach_session(s.clone());
        echo.push((s.clone(), bot_sdk::EchoBot::new(slot)));
    }

    let obs_slot: Arc<Mutex<Option<Observation>>> = Arc::new(Mutex::new(None));
    let end_slot: Arc<Mutex<Option<EndState>>> = Arc::new(Mutex::new(None));
    let closed = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel::<PlayerCommand>();
    let (obs_tx, obs_rx) = (obs_slot.clone(), end_slot.clone());
    let _ = &closed;
    let tick_hz = rules.tick_hz.max(1) as u64;

    trace(&format!(
        "内嵌宿主: seed {} tick_hz {} 对手 echo 席位 {:?}",
        cfg.seed,
        rules.tick_hz,
        echo.iter().map(|(s, _)| s.slot).collect::<Vec<_>>()
    ));

    thread::spawn(move || {
        let tick_len = 1000 / tick_hz;
        // 动态倍速（与 TCP 宿主同口径）：`SetSpeed` 只改节拍，不改世界状态。
        let mut speed_now: f64 = 1.0;
        let mut next_at = Instant::now();
        let mut t: u64 = 0;
        // 开局首帧（tick 0 状态）。
        push_frames(&engine, &my_session, &echo);
        loop {
            engine.inject_now(t * tick_len);
            // UI 指令 → 连接 FIFO → 提交进引擎（会话校验同 TCP 宿主侧）。
            while let Ok(cmd) = cmd_rx.try_recv() {
                // 游戏速度 = 宿主 pacing 参数（内嵌同口径）：先摘出来再生效。
                if let protocol::CommandKind::SetSpeed { permille } = &cmd.kind {
                    speed_now = ((*permille).clamp(250, 5_000) as f64) / 1000.0;
                }
                let _ = conn.send(cmd);
            }
            let _ = conn.flush_to(&mut engine);
            // echo 对手（观察 → 无害 Stop）。
            for (s, bot) in echo.iter_mut() {
                if let Some(obs) = s.obs_queue.pop() {
                    if let Some(cmd) = bot.on_observation(&obs) {
                        // 丢弃类不中止（与无头宿主同口径）。
                        let _ = engine.submit(s, cmd);
                    }
                }
            }
            let ended = engine.end_state().is_some();
            if !ended {
                engine.step();
                t += 1;
                push_frames(&engine, &my_session, &echo);
            }
            // 本席位最新帧出队到最新（背压丢帧 = 只看最新）。
            while let Ok(Some(obs)) = conn.recv_obs() {
                *obs_tx.lock().expect("obs 锁") = Some(obs);
            }
            if let Some(end) = engine.end_state() {
                *obs_rx.lock().expect("end 锁") = Some(end.clone());
            }
            if ended {
                // 终局冻结（不重裁）：线程保活，画面停在终局横幅。
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            // 实时节拍（逻辑时钟 = tick * tick_len，引擎不读墙钟）。
            // 增量排程：改倍速下一 tick 即生效；落后 >0.5s 重新对齐。
            let step_ms = tick_len as f64 / speed_now.max(0.05);
            next_at += Duration::from_secs_f64(step_ms / 1000.0);
            let now = Instant::now();
            if next_at > now {
                thread::sleep(next_at - now);
            } else if now.duration_since(next_at) > Duration::from_millis(500) {
                next_at = now;
            }
        }
    });
    Ok(Net {
        ai_lines: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        ai_dead: Arc::new(Mutex::new(None)),
        ai_status: Arc::new(Mutex::new(None)),
        obs: obs_slot,
        end: end_slot,
        closed,
        cmd_tx,
        guard: launcher::ChildGuard::new(),
    })
}

/// 宿主侧推帧（每席位一队列；满则丢新帧，模拟永不阻塞）。
fn push_frames(engine: &Engine, mine: &Session, echo: &[(Session, bot_sdk::EchoBot)]) {
    for s in std::iter::once(mine).chain(echo.iter().map(|(s, _)| s)) {
        let obs = engine.observation(s.slot, s.role.clone());
        engine.push_observation(&s.obs_queue, obs);
    }
}

/// I/O 线程包装（TCP 与内嵌共用出口结构：观察帧 + 指令通道）。
///
/// C3（审查 B25）：TCP 连接读写分线程——读线程阻塞在 `recv_obs` 时，写线程
/// 仍能立刻把指令发出去（不再等下一帧观察；0.25×/终局冻结也即时响应）。
/// 内存连接（或拆分子失败）仍走单线程旧路径。
pub(crate) fn spawn_io(mut conn: Connection) -> Net {
    let obs_slot: Arc<Mutex<Option<Observation>>> = Arc::new(Mutex::new(None));
    let end_slot: Arc<Mutex<Option<EndState>>> = Arc::new(Mutex::new(None));
    let closed = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel::<PlayerCommand>();
    if let Ok((mut reader, mut writer)) = conn.try_split() {
        let (obs_tx, closed_r) = (obs_slot.clone(), closed.clone());
        thread::spawn(move || loop {
            match reader.recv_obs() {
                Ok(Some(obs)) => *obs_tx.lock().expect("obs 锁") = Some(obs),
                Ok(None) => {}
                Err(_) => {
                    closed_r.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
        let closed_w = closed.clone();
        thread::spawn(move || {
            while let Ok(cmd) = cmd_rx.recv() {
                if writer.send(cmd).is_err() {
                    closed_w.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
    } else {
        let (obs_tx, closed_t) = (obs_slot.clone(), closed.clone());
        thread::spawn(move || loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                if conn.send(cmd).is_err() {
                    closed_t.store(true, Ordering::SeqCst);
                    return;
                }
            }
            match conn.recv_obs() {
                Ok(Some(obs)) => *obs_tx.lock().expect("obs 锁") = Some(obs),
                Ok(None) => {}
                Err(_) => {
                    closed_t.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
    }
    Net {
        ai_lines: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        ai_dead: Arc::new(Mutex::new(None)),
        ai_status: Arc::new(Mutex::new(None)),
        obs: obs_slot,
        end: end_slot,
        closed,
        cmd_tx,
        guard: launcher::ChildGuard::new(),
    }
}

/// 构造输入层 `View`（构造一次；放置/框选/拾取使用显示坐标与当前矿量）。
fn make_view<'a>(
    entities: &'a [EntityView],
    map: &'a MapData,
    ore: &'a [u32],
    disp: &'a std::collections::BTreeMap<u64, (f32, f32)>,
    pending: &'a [u32],
    rules: &'a Ruleset,
    screen: (f32, f32),
) -> View<'a> {
    View { entities, map, ore, pending, rules, screen, disp: Some(disp) }
}

/// 播报/音效计时器状态（从旧 run() 循环局部变量抽出）。
struct AudioState {
    last_damage_at: Option<f64>,
    last_incoming_sfx: Instant,
    last_nofunds_sfx: Instant,
    last_shot_sfx: Instant,
    last_harvest_sfx: Instant,
    last_build_sfx: Instant,
    prev_funds: Option<i64>,
    low_power_announced: bool,
    announced_end: bool,
}

impl AudioState {
    fn new() -> Self {
        let now = Instant::now();
        AudioState {
            last_damage_at: None,
            last_incoming_sfx: now - Duration::from_secs(10),
            last_nofunds_sfx: now - Duration::from_secs(20),
            last_shot_sfx: now - Duration::from_secs(5),
            last_harvest_sfx: now - Duration::from_secs(5),
            last_build_sfx: now - Duration::from_secs(5),
            prev_funds: None,
            low_power_announced: false,
            announced_end: false,
        }
    }
}

/// 每个新观察 tick 的 EVA 播报 / 音效事件（纯消费 [`obs_cache::FrameEvents`]）。
#[allow(clippy::too_many_arguments)]
fn handle_audio_events(
    sfx: Option<&audio::Audio>,
    ui: &UiState,
    rules: &Ruleset,
    obs: &Observation,
    fe: &obs_cache::FrameEvents,
    st: &mut AudioState,
    end: Option<&engine::EndState>,
    watched: Option<PlayerId>,
) {
    let Some(a) = sfx else { return };
    // 新建筑/新单位出现即播；终局播胜负。
    for (_, kind) in &fe.new_own {
        let Some(def) = rules.items.get(kind) else { continue };
        if def.is_conyard {
            a.eva(&a.conyard_ready);
        } else if def.is_structure() {
            a.eva(&a.building_complete);
        } else {
            a.eva(&a.unit_ready);
        }
    }
    // 敌军来袭：只有新敌人进入威胁圈才播（持续贴近不刷屏）。
    if !ui.spectator
        && fe.fresh_threat
        && st.last_incoming_sfx.elapsed().as_secs_f32() > 8.0
    {
        st.last_incoming_sfx = Instant::now();
        trace(&format!("EVA 敌军来袭（威胁 {} 个）", fe.threats.len()));
        a.eva(&a.enemy_incoming);
    }
    if !st.announced_end {
        if let Some(end) = end {
            use engine::Verdict;
            match ui::end_sound(end, ui.slot, ui.spectator, watched) {
                Some(Verdict::Win) => a.eva(&a.victory),
                Some(Verdict::Lose) => a.eva(&a.defeat),
                _ => {}
            }
            st.announced_end = true;
        }
    }
    // 任意掉血 = 有交火：枪声（高频节流）。
    if fe.any_damaged && st.last_shot_sfx.elapsed().as_secs_f32() > 0.12 {
        a.sfx(&a.shot);
        st.last_shot_sfx = Instant::now();
    }
    // C4：只有己方建筑掉血才播「基地遭到攻击」（节流 5 秒）。
    if fe.base_attacked {
        let now = get_time();
        if obs_cache::should_announce(st.last_damage_at, now, 5.0) {
            a.eva(&a.base_attacked);
            st.last_damage_at = Some(now);
        }
    }
    // 资金上涨 = 矿车卸货 → 采矿音（节流 2.5s）。
    if !ui.spectator {
        let f = obs.economy.funds;
        if let Some(p) = st.prev_funds {
            if f > p && st.last_harvest_sfx.elapsed().as_secs_f32() > 2.5 {
                a.sfx(&a.harvest);
                st.last_harvest_sfx = Instant::now();
            }
        }
        st.prev_funds = Some(f);
    }
    // 生产队列推进 = 建造音（节流 2s）。
    if obs.production.iter().any(|q| q.progress > 0)
        && st.last_build_sfx.elapsed().as_secs_f32() > 2.0
    {
        a.build(&a.build);
        st.last_build_sfx = Instant::now();
    }
    // 消失的实体 → 爆炸；敌方建造厂消失 → 专门播报。
    for (_, owner, is_cy) in &fe.disappeared {
        a.sfx(&a.boom);
        if *owner != ui.slot && *is_cy {
            a.eva(&a.enemy_conyard_down);
        }
    }
    // 资金见底提示（限流 8s）。
    if !ui.spectator
        && obs.economy.funds < 600
        && st.last_nofunds_sfx.elapsed().as_secs_f32() > 8.0
    {
        st.last_nofunds_sfx = Instant::now();
        a.eva(&a.no_funds);
    }
    // 断电（供需翻转）只播一次。
    let (sup, dem) = (obs.economy.power_supply, obs.economy.power_demand);
    if !ui.spectator {
        if dem > sup && !st.low_power_announced {
            a.eva(&a.low_power);
            st.low_power_announced = true;
        } else if dem <= sup {
            st.low_power_announced = false;
        }
    }
}

/// 游戏主循环状态（run() 只保留取输入 → 更新 → 绘制的顶层顺序）。
struct Game {
    cfg: Cfg,
    map: MapData,
    rules: Ruleset,
    net: Net,
    cjk_font: Option<Font>,
    lang: l10n::Lang,
    ui: UiState,
    cache: obs_cache::ObsCache,
    empty_obs: Observation,
    sprites: Option<sprites::Sprites>,
    sfx: Option<audio::Audio>,
    audio: AudioState,
    last_mouse_move_secs: f64,
    last_mouse_pos: (f32, f32),
    ai_view_end: Option<usize>,
    last_obs: Option<Observation>,
    disp: std::collections::BTreeMap<u64, (f32, f32)>,
    ground: std::cell::RefCell<render::GroundCache>,
    framed_once: bool,
    shot_banner_done: bool,
    demo_start: Instant,
    demo_next: usize,
    fired: Vec<usize>,
    replay: Option<replay::ReplayUi>,
    replay_skip_audio: bool,
    replay_drag: Option<u64>,
}

impl Game {
    async fn new(
        cfg: Cfg,
        map: MapData,
        rules: Ruleset,
        net: Net,
        cjk_font: Option<Font>,
        lang: l10n::Lang,
        replay: Option<replay::ReplayUi>,
    ) -> Self {
        let mut ui = UiState::new(
            cfg.slot,
            cfg.spectator,
            Camera { x: map.w as f32 / 2.0, y: map.h as f32 / 2.0, zoom: 48.0 },
        );
        ui.lang = lang;
        // 离线烘焙精灵（缺失则整局退回程序化几何，不阻塞开局）。
        let sprites = sprites::Sprites::load();
        trace(&format!(
            "精灵资产: {}",
            match &sprites {
                Some(sp) => format!("已加载 {} 个条目（Blender 方案 B）", sp.len()),
                None => "缺失 → 程序化几何".to_string(),
            }
        ));
        let sfx = audio::Audio::load().await;
        // 启动器选过的初始速度：只影响 UI 显示（真正节拍由宿主 `--speed` 决定）。
        ui.speed_permille = cfg.initial_speed_permille;
        trace(&format!(
            "语言: {}（CJK 字体 {}）",
            if lang.zh() { "中文" } else { "English" },
            if cjk_font.is_some() { "已加载" } else { "未找到" }
        ));
        let cache = obs_cache::ObsCache::new(&map);
        let empty_obs = hud_input::empty_obs(cfg.slot);
        Game {
            cfg,
            map,
            rules,
            net,
            cjk_font,
            lang,
            ui,
            cache,
            empty_obs,
            sprites,
            sfx,
            audio: AudioState::new(),
            last_mouse_move_secs: get_time(),
            last_mouse_pos: mouse_position(),
            ai_view_end: None,
            last_obs: None,
            disp: std::collections::BTreeMap::new(),
            ground: std::cell::RefCell::new(render::GroundCache::new()),
            framed_once: false,
            shot_banner_done: false,
            demo_start: Instant::now(),
            demo_next: 0,
            fired: Vec::new(),
            replay,
            replay_skip_audio: false,
            replay_drag: None,
        }
    }

    /// HUD 面板布局（命中判定与 hud_click 共用）。
    fn hud_layout(&self, screen: (f32, f32)) -> ui::HudLayout {
        ui::HudLayout {
            selection_panel: !self.ui.selection.is_empty(),
            ai_panel: self.cfg.llm.is_some().then(|| ui::ai_panel_rect(screen.1)),
            settings_open: self.ui.settings_open,
            map_w: self.map.w,
            map_h: self.map.h,
            screen,
            icon_rects: ui::icon_rects_for(screen, &self.rules, self.ui.active_tab),
        }
    }

    /// 一帧：取观察 → HUD/世界输入 → 播报/音效 → 相机/平滑 → 绘制。
    fn step(&mut self) {
        let screen = (screen_width(), screen_height());
        // 光标：只在「窗口前台 + 指针在窗内 + 没有模态面板」时隐藏系统光标并自绘。
        let custom_cursor = !self.ui.settings_open && pointer_in_window();
        show_mouse(!custom_cursor);
        // C5：跟踪鼠标最后移动时刻（边缘滚屏的通用失焦/移出保护）。
        let mp_now = mouse_position();
        if mp_now != self.last_mouse_pos {
            self.last_mouse_pos = mp_now;
            self.last_mouse_move_secs = get_time();
        }
        // F2 = 设置面板开关。
        if is_key_pressed(KeyCode::F2) {
            self.ui.settings_open = !self.ui.settings_open;
            self.ui.quit_armed = false;
        }
        if let Some(a) = self.sfx.as_ref() {
            a.set_channels(self.ui.audio_master, self.ui.audio_eva, self.ui.audio_build);
        }
        // 回放：先处理输入/控制，再按回放时钟推进并注入观察帧。
        if self.replay.is_some() {
            self.step_replay_input(screen);
            let res = self
                .replay
                .as_mut()
                .map(|rp| rp.advance(get_frame_time() as f64));
            if let Some(res) = res {
                self.apply_replay_step(res);
            }
        }
        let replay_skip_audio_frame = std::mem::take(&mut self.replay_skip_audio);
        // 1. 取最新观察帧（权威状态唯一来源）+ 一次性差分缓存。
        let mut fe: Option<obs_cache::FrameEvents> = None;
        if let Some(o) = self.net.obs.lock().expect("obs 锁").take() {
            if let Some(wire) = &o.end_state {
                *self.net.end.lock().expect("end 锁") = Some(end_from_wire(wire));
            }
            if self.ui.defeated.is_none() && !self.cfg.spectator && self.cfg.teams.len() > 2 {
                if let Some(r) = ui::own_elimination(&o, self.cfg.slot) {
                    self.ui.defeated = Some(r);
                    self.ui.spectator = true;
                }
            }
            fe = Some(self.cache.on_new_obs(&o, &self.rules, self.cfg.slot));
            // PF10：只在观察帧到达时清一次已消失实体的平滑坐标（原实现每帧 O(n²)）。
            let alive: std::collections::BTreeSet<u64> =
                o.entities.iter().map(|e| e.id).collect();
            self.disp.retain(|id, _| alive.contains(id));
            self.last_obs = Some(o);
        }
        if replay_skip_audio_frame {
            fe = None;
        }
        if let Some(obs) = &self.last_obs {
            self.ui.sync(obs.tick, &obs.entities, &obs.pending_placement, &self.rules);
            if !self.framed_once {
                self.framed_once = true;
                if !self.cfg.spectator {
                    if let Some(e) = obs.entities.iter().find(|e| e.owner == self.cfg.slot) {
                        let (cx, cy, w, h) = input::entity_cells(&self.rules, e);
                        self.ui.camera.x = cx as f32 + w as f32 / 2.0;
                        self.ui.camera.y = cy as f32 + h as f32 / 2.0;
                    }
                }
                self.ui.camera.clamp_to_map(self.map.w, self.map.h, screen);
                trace(&format!(
                    "首帧观察: tick {} 实体 {} 经济 funds {} power {}/{}",
                    obs.tick,
                    obs.entities.len(),
                    obs.economy.funds,
                    obs.economy.power_supply,
                    obs.economy.power_demand
                ));
            }
        }
        // 2. 输入 → HUD 点击 + 世界输入 → 指令。
        self.process_input(screen);
        if !replay_skip_audio_frame {
            // 2.4/2.45 EVA 播报 + 音效（按新观察 tick 差分结果）。
            if let (Some(fe), Some(obs)) = (fe.as_ref(), self.last_obs.as_ref()) {
                let end_guard = self.net.end.lock().expect("end 锁");
                handle_audio_events(
                    self.sfx.as_ref(),
                    &self.ui,
                    &self.rules,
                    obs,
                    fe,
                    &mut self.audio,
                    end_guard.as_ref(),
                    self.cfg.economy_seat,
                );
            }
            // 终局帧即使 tick 未变也要播一次胜负音。
            if !self.audio.announced_end {
                if let Some(a) = self.sfx.as_ref() {
                    let end_guard = self.net.end.lock().expect("end 锁");
                    if let Some(end) = end_guard.as_ref() {
                        use engine::Verdict;
                        match ui::end_sound(end, self.ui.slot, self.ui.spectator, self.cfg.economy_seat) {
                            Some(Verdict::Win) => a.eva(&a.victory),
                            Some(Verdict::Lose) => a.eva(&a.defeat),
                            _ => {}
                        }
                        self.audio.announced_end = true;
                    }
                }
            }
        }
        // 3. 相机 + 显示平滑；4. 绘制。
        self.step_camera(screen);
        self.step_disp();
        self.draw(screen);
    }

    /// HUD 点击 + 世界输入（C1 过滤与 C10 hud_input 归位）。
    fn process_input(&mut self, screen: (f32, f32)) {
        let mut evs = if self.cfg.demo { Vec::new() } else { collect_events() };
        if self.replay.is_some() && !self.ui.settings_open {
            let layout = replay::controls_layout(screen);
            let (bx, by, bw, bh) = layout.bar;
            let in_bar = |x: f32, y: f32| x >= bx && x <= bx + bw && y >= by && y <= by + bh;
            evs.retain(|ev| match ev {
                Ev::Move(x, y) => !in_bar(*x, *y),
                Ev::Down { x, y, .. } | Ev::Up { x, y, .. } => !in_bar(*x, *y),
                _ => true,
            });
        }
        let mut fired: Vec<usize> = Vec::new();
        while self.cfg.demo && self.demo_next < DEMO_TIMELINE.len() {
            let el = self.demo_start.elapsed().as_millis() as u64;
            let (at, _step) = DEMO_TIMELINE[self.demo_next];
            if el < at {
                break;
            }
            let step = self.demo_next;
            evs.extend(demo_fire(
                step,
                &self.cfg,
                &self.map,
                &self.rules,
                &self.ui,
                self.last_obs.as_ref(),
                screen,
            ));
            fired.push(step);
            self.demo_next += 1;
        }
        self.fired = fired;
        // PF10：直接借用观察面的待放置列表（不每帧 clone）。
        let pend: &[u32] = self
            .last_obs
            .as_ref()
            .map(|o| o.pending_placement.as_slice())
            .unwrap_or(&[]);
        // demo 合成：真实流程要等生产完工（pending），这里在放置相关步骤保持预览，
        // 仅为「预览/非法拒绝/合法放置」画面与截图；不影响正式流程。
        if self.cfg.demo
            && (8..=12).contains(&self.demo_next)
            && !self.fired.contains(&7)
            && self.ui.placing.is_none()
        {
            if let Some((item, _)) = self.rules.items.iter().find(|(_, d)| {
                d.is_structure()
            }) {
                self.ui.placing = Some(*item);
            }
        }
        let mut cmds: Vec<PlayerCommand> = Vec::new();
        let mut world_evs: Vec<Ev> = Vec::new();
        let layout = self.hud_layout(screen);
        if self.cfg.demo {
            world_evs = evs;
        } else {
            for ev in evs {
                if let Some(input) = hud_input::InputEvent::from_ev(ev) {
                    let obs_ref = self.last_obs.as_ref().unwrap_or(&self.empty_obs);
                    let res = hud_input::hud_click(
                        &mut self.ui,
                        obs_ref,
                        &self.rules,
                        &layout,
                        &input,
                    );
                    if res.quit {
                        self.quit_gracefully();
                        std::process::exit(0);
                    }
                    if res.click_sfx {
                        if let Some(a) = self.sfx.as_ref() {
                            a.sfx(&a.click);
                        }
                    }
                    cmds.extend(res.cmds);
                    if res.consumed {
                        continue;
                    }
                }
                world_evs.push(ev);
            }
        }
        let layout = self.hud_layout(screen);
        for ev in world_evs {
            // 设置面板打开时：Esc 只关面板（不退放置/不投降）。
            if self.ui.settings_open && matches!(ev, Ev::Esc) {
                self.ui.settings_open = false;
                self.ui.quit_armed = false;
                continue;
            }
            // C1：指针在 HUD 上 → 本帧按下/抬起不进世界（拖动中在 HUD 抬起仍交给世界收尾）。
            if let Ev::Down { x, y, .. } | Ev::Up { x, y, .. } = ev {
                let hit_hud = ui::hud_hit(screen, (x, y), &layout);
                let drag_active = self.ui.drag_from.is_some() || self.ui.right_drag_from.is_some();
                let is_up = matches!(ev, Ev::Up { .. });
                if hit_hud && !(is_up && drag_active) {
                    continue;
                }
            }
            let entities = self
                .last_obs
                .as_ref()
                .map(|o| o.entities.as_slice())
                .unwrap_or(&[]);
            let view = make_view(
                entities,
                &self.map,
                &self.cache.ore_now,
                &self.disp,
                pend,
                &self.rules,
                screen,
            );
            cmds.extend(self.ui.on_event(ev, &view));
        }
        // 右键抬起事件丢失（窗口外松开 / 失焦）→ 兜底清拖拽状态。
        if !is_mouse_button_down(MouseButton::Right) {
            self.ui.abort_right_drag();
        }
        for cmd in cmds {
            trace(&format!(
                "→ 指令 seq {} tick {} {:?} ({})",
                cmd.seq,
                cmd.tick,
                cmd.kind,
                if self.cfg.spectator { "旁观不应出现！" } else { "ok" }
            ));
            if let Some(a) = self.sfx.as_ref() {
                a.sfx(&a.click);
            }
            if self.net.cmd_tx.send(cmd).is_err() {
                trace("指令通道已关闭（宿主收尾）");
            }
        }
    }

    /// 应用回放引擎返回的一步结果：注入观察帧；seek 时重置缓存/音效避免刷屏。
    fn apply_replay_step(&mut self, res: Result<replay::ReplayStep, engine::ReplayError>) {
        match res {
            Ok(replay::ReplayStep::Frame { obs, seeked }) => {
                if seeked {
                    self.cache = obs_cache::ObsCache::new(&self.map);
                    self.audio = AudioState::new();
                    self.disp.clear();
                    self.last_obs = None;
                    self.replay_skip_audio = true;
                    let end = self.replay.as_ref().and_then(|r| r.end_state().cloned());
                    *self.net.end.lock().expect("end 锁") = end;
                }
                *self.net.obs.lock().expect("obs 锁") = Some(obs);
            }
            Ok(replay::ReplayStep::Unchanged) => {}
            Err(e) => {
                if let Some(rp) = self.replay.as_mut() {
                    rp.set_playing(false);
                    rp.set_drag_preview(None);
                }
                self.replay_drag = None;
                self.ui.status = l10n::fmt_lang(self.lang, "replay_play_error", &[&e.to_string()]);
                trace(&format!("回放推进失败: {e}"));
            }
        }
    }

    /// 回放模式输入：快捷键、控制条按钮与进度条拖动（暂停/seek/退出）。
    fn step_replay_input(&mut self, screen: (f32, f32)) {
        if self.ui.settings_open {
            return;
        }
        let mut drag = self.replay_drag;
        let mut pending: Option<Result<replay::ReplayStep, engine::ReplayError>> = None;
        let mut exit = false;
        if let Some(rp) = self.replay.as_mut() {
            if is_key_pressed(KeyCode::Space) && drag.is_none() {
                rp.toggle_play();
            }
            if is_key_pressed(KeyCode::Comma) {
                pending = Some(rp.step(-1));
            }
            if is_key_pressed(KeyCode::Period) {
                pending = Some(rp.step(1));
            }
            if is_key_pressed(KeyCode::LeftBracket) {
                rp.cycle_speed(-1);
            }
            if is_key_pressed(KeyCode::RightBracket) {
                rp.cycle_speed(1);
            }
            let layout = replay::controls_layout(screen);
            let mouse = mouse_position();
            let pressed = is_mouse_button_pressed(MouseButton::Left);
            let down = is_mouse_button_down(MouseButton::Left);
            let released = is_mouse_button_released(MouseButton::Left);
            if pressed {
                if let Some(hit) = replay::hit_control(&layout, mouse) {
                    match hit {
                        replay::ReplayControl::PlayPause => rp.toggle_play(),
                        replay::ReplayControl::Slower => rp.cycle_speed(-1),
                        replay::ReplayControl::Faster => rp.cycle_speed(1),
                        replay::ReplayControl::StepBack => pending = Some(rp.step(-1)),
                        replay::ReplayControl::StepFwd => pending = Some(rp.step(1)),
                        replay::ReplayControl::Exit => exit = true,
                        replay::ReplayControl::Timeline => {
                            rp.set_playing(false);
                            let tick = replay::tick_at_timeline_x(
                                mouse.0,
                                layout.timeline,
                                rp.total_ticks(),
                            );
                            drag = Some(tick);
                            rp.set_drag_preview(Some(tick));
                        }
                    }
                }
            }
            if down {
                if drag.is_some() {
                    let tick = replay::tick_at_timeline_x(
                        mouse.0,
                        layout.timeline,
                        rp.total_ticks(),
                    );
                    drag = Some(tick);
                    rp.set_drag_preview(Some(tick));
                }
            }
            if released {
                if let Some(tick) = drag.take() {
                    rp.set_drag_preview(None);
                    pending = Some(rp.seek(tick));
                }
            }
        }
        self.replay_drag = drag;
        if exit {
            std::process::exit(0);
        }
        if let Some(res) = pending {
            self.apply_replay_step(res);
        }
    }

    /// 用户确认退出：先让对局以合法方式收尾并等待宿主完成 flush/打包，再清理退出。
    fn quit_gracefully(&mut self) {
        let has_children = !self.net.guard.children_mut().is_empty();
        if self.cfg.llm.is_some() && self.net.guard.children_mut().len() >= 2 {
            if let Some(bot) = self.net.guard.children_mut().last_mut() {
                let _ = bot.kill();
                let _ = bot.wait();
                trace("退出游戏：已终止本地 AI 替身 Bot，等待宿主收尾");
            }
        } else if has_children {
            let ended = self.net.end.lock().expect("end 锁").is_some();
            if !ended {
                if let Some(cmd) = self.ui.resign_cmd() {
                    let _ = self.net.cmd_tx.send(cmd);
                    trace("退出游戏：发送 Resign，等待宿主收尾");
                }
            }
        }
        let exited = launcher::wait_host_exit(&mut self.net.guard, Duration::from_secs(5));
        trace(if exited {
            "宿主已收尾退出"
        } else {
            "等待宿主退出超时，强制清理子进程"
        });
        self.net.guard.kill_now();
    }

    /// 相机平移：方向键 + 屏幕边缘滚屏（C5：贴边 1.5 秒无鼠标移动自动停止）。
    fn step_camera(&mut self, screen: (f32, f32)) {
        let frame = (get_frame_time() * 60.0).clamp(0.0, 3.0);
        let speed = 0.45 * 24.0 / self.ui.camera.zoom.max(1.0) * 24.0 * frame;
        let key_dx =
            (is_key_down(KeyCode::Right) as i32 - is_key_down(KeyCode::Left) as i32) as f32;
        let key_dy =
            (is_key_down(KeyCode::Down) as i32 - is_key_down(KeyCode::Up) as i32) as f32;
        let (edge_dx, edge_dy) =
            if self.ui.settings_open || self.cfg.demo || !pointer_in_window() {
                (0.0, 0.0)
            } else {
                let (mx, my) = mouse_position();
                let (dx, dy) = input::edge_scroll(mx, my, screen);
                let at_edge = dx != 0.0 || dy != 0.0;
                if input::edge_scroll_allowed(self.last_mouse_move_secs, get_time(), at_edge) {
                    (dx, dy)
                } else {
                    (0.0, 0.0)
                }
            };
        let (pan_x, pan_y) = (key_dx + edge_dx, key_dy + edge_dy);
        if pan_x != 0.0 || pan_y != 0.0 {
            let k = if edge_dx != 0.0 || edge_dy != 0.0 { 1.35 } else { 1.0 };
            self.ui.camera.pan_screen(pan_x * speed * k, pan_y * speed * k);
        }
        self.ui.camera.clamp_to_map(self.map.w, self.map.h, screen);
    }

    /// 实体显示坐标平滑：朝权威位置逐帧逼近（消除 20Hz 采样的格子跳动）。
    fn step_disp(&mut self) {
        if let Some(obs) = self.last_obs.as_ref() {
            let k = (get_frame_time() * 18.0).clamp(0.0, 1.0);
            for e in &obs.entities {
                let tx = e.pos_x as f32 / COORD_SCALE as f32;
                let ty = e.pos_y as f32 / COORD_SCALE as f32;
                match self.disp.get_mut(&e.id) {
                    Some(p) => {
                        p.0 += (tx - p.0) * k;
                        p.1 += (ty - p.1) * k;
                    }
                    None => {
                        self.disp.insert(e.id, (tx, ty));
                    }
                }
            }
        }
    }

    /// 绘制（含 `--shot-dir` 截图与 AI 面板全局锚点滚动）。
    fn draw(&mut self, screen: (f32, f32)) {
        let pend: &[u32] = self
            .last_obs
            .as_ref()
            .map(|o| o.pending_placement.as_slice())
            .unwrap_or(&[]);
        let fired = std::mem::take(&mut self.fired);
        let end_guard = self.net.end.lock().expect("end 锁");
        let scene = Scene {
            obs: self.last_obs.as_ref(),
            map: &self.map,
            ore: &self.cache.ore_now,
            disp: &self.disp,
            rules: &self.rules,
            ui: &self.ui,
            facings: &self.cache.facings,
            turrets: &self.cache.turrets,
            shots: &self.cache.shot_fx,
            sprites: self.sprites.as_ref(),
            lang: self.lang,
            font: self.cjk_font.as_ref(),
            end: end_guard.as_ref(),
            teams: &self.cfg.teams,
            closed: self.net.closed.load(Ordering::SeqCst),
            ground: &self.ground,
        };
        if let Some(dir) = &self.cfg.shot_dir {
            for s in &fired {
                if let Some((_, name)) = SHOT_STEPS.iter().find(|(i, _)| i == s) {
                    render_shot(dir, name, &scene, self.lang, self.cjk_font.as_ref());
                }
            }
            if !self.shot_banner_done && scene.end.is_some() {
                render_shot(dir, "shot_banner", &scene, self.lang, self.cjk_font.as_ref());
                self.shot_banner_done = true;
            }
        }
        render::draw(&scene);
        ui::draw_sidebar(
            scene.obs,
            scene.rules,
            scene.map,
            scene.ore,
            &scene.ui.camera,
            self.ui.slot,
            self.ui.spectator,
            self.cfg.economy_seat,
            self.ui.active_tab,
            pend,
            self.lang,
            self.cjk_font.as_ref(),
            self.sprites.as_ref(),
        );
        ui::draw_selection_panel(
            scene.obs,
            scene.rules,
            &self.ui.selection,
            self.lang,
            self.cjk_font.as_ref(),
            self.sprites.as_ref(),
        );
        if self.cfg.llm.is_some() {
            let dead = self.net.ai_dead.lock().expect("ai dead").clone();
            let status = self.net.ai_status.lock().expect("ai status").clone();
            let finished = end_guard.is_some();
            let (px, py, pw, ph) = ui::ai_panel_rect(screen.1);
            let (mxp, myp) = mouse_position();
            let hover = mxp >= px && mxp <= px + pw && myp >= py && myp <= py + ph;
            let status_rows = ui::ai_panel_status_rows(status.as_deref());
            let visible = ui::ai_panel_visible_rows(screen.1, status_rows);
            // PF11：锁内只做滚动钳制 + 拷出可见窗口（≤ 面板行数），立刻释放锁。
            let (window, local_total, dropped, clamped_local, end_row) = {
                let lines = self.net.ai_lines.lock().expect("ai lines");
                let dropped = ui::ai_dropped_rows(&lines);
                let local_total = ui::ai_panel_row_count(&lines);
                let total = local_total + dropped as usize;
                let mut ai_view_end = self.ai_view_end;
                if hover {
                    let (_, wheel_y) = mouse_wheel();
                    if wheel_y != 0.0 {
                        ai_view_end = ui::ai_view_end(ai_view_end, wheel_y, total, visible);
                    }
                }
                if is_key_pressed(KeyCode::PageUp) {
                    ai_view_end = ui::ai_view_page(ai_view_end, 1, total, visible);
                }
                if is_key_pressed(KeyCode::PageDown) {
                    ai_view_end = ui::ai_view_page(ai_view_end, -1, total, visible);
                }
                let local_view = ui::ai_local_view(ai_view_end, dropped, local_total, visible);
                let (start, end, clamped_local) =
                    ui::ai_visible_window(local_total, local_view, visible);
                let window: Vec<String> = lines
                    .iter()
                    .skip(start)
                    .take(end.saturating_sub(start))
                    .cloned()
                    .collect();
                (window, local_total, dropped, clamped_local, end)
            };
            self.ai_view_end = ui::ai_global_view(clamped_local, dropped);
            ui::draw_ai_panel_window(
                &window,
                local_total,
                clamped_local,
                end_row,
                ui::panel_dead(dead.as_deref(), finished),
                status.as_deref(),
                self.lang,
                self.cjk_font.as_ref(),
            );
        }
        ui::draw_message_bar(&self.ui.status, self.lang, self.cjk_font.as_ref());
        ui::draw_settings_button(self.ui.settings_open, self.lang, self.cjk_font.as_ref());
        ui::draw_settings_panel(&self.ui, self.lang, self.cjk_font.as_ref());
        if let Some(rp) = self.replay.as_ref() {
            if !self.ui.settings_open {
                let layout = replay::controls_layout(screen);
                replay::draw_controls(rp, &layout, self.lang, self.cjk_font.as_ref());
            }
        }
        if let Some(result) = self.ui.defeated {
            render::draw_defeat_overlay(result);
        }
        // 用「画这一帧时」的状态再判一次：本帧刚按 Esc 开面板也能立刻还回系统光标。
        if !self.ui.settings_open && pointer_in_window() {
            ui::draw_custom_cursor(scene.obs, scene.rules, scene.map, scene.ore, scene.ui);
        }
    }

    fn demo_done(&self) -> bool {
        if !self.cfg.demo || self.demo_next < DEMO_TIMELINE.len() {
            return false;
        }
        let (last_at, _) = DEMO_TIMELINE[DEMO_TIMELINE.len() - 1];
        self.demo_start.elapsed().as_millis() as u64 > last_at + 2500
    }
}

/// 游戏主循环（macroquad 帧循环）：状态与行为在 [`Game`] 中，顶层只留帧调度。
async fn run(
    cfg: Cfg,
    map: MapData,
    rules: Ruleset,
    net: Net,
    cjk_font: Option<Font>,
    lang: l10n::Lang,
    replay: Option<replay::ReplayUi>,
) {
    let bench = cfg.bench && cfg.demo;
    let mut game = Game::new(cfg, map, rules, net, cjk_font, lang, replay).await;
    let mut bench_ms: Vec<f64> = Vec::new();
    let mut frames: u64 = 0;
    loop {
        let t0 = Instant::now();
        game.step();
        let work_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if bench {
            frames += 1;
            // 前两帧包含材质/字体首次上传，不计入稳定态帧时间。
            if frames > 2 {
                bench_ms.push(work_ms);
            }
            if game.demo_start.elapsed().as_millis() as u64 >= 10_000 {
                print_bench(&mut bench_ms);
                std::process::exit(0);
            }
        }
        if game.demo_done() {
            trace("demo 冒烟脚本走完，自动退出");
            std::process::exit(0);
        }
        next_frame().await;
    }
}

/// `--demo --bench` 输出：一行便于脚本解析的 `bench avg_ms=.. p95_ms=.. max_ms=..`。
fn print_bench(ms: &mut Vec<f64>) {
    if ms.is_empty() {
        println!("bench avg_ms=0.000 p95_ms=0.000 max_ms=0.000 frames=0");
        return;
    }
    ms.sort_by(|a, b| a.total_cmp(b));
    let sum: f64 = ms.iter().sum();
    let avg = sum / ms.len() as f64;
    let idx = ((ms.len() as f64 * 0.95).ceil() as usize).saturating_sub(1).min(ms.len() - 1);
    let p95 = ms[idx];
    let max = *ms.last().unwrap();
    println!(
        "bench avg_ms={avg:.3} p95_ms={p95:.3} max_ms={max:.3} frames={}",
        ms.len()
    );
}

/// macroquad 事件 → 抽象 [`Ev`]。指针移动**每帧无条件**转发（含无按键悬停），
/// 放置预览/框选锚点才能逐帧跟随指针。
fn collect_events() -> Vec<Ev> {
    let mut evs = Vec::new();
    let (mx, my) = mouse_position();
    evs.push(Ev::Move(mx, my));
    for (btn, right) in [(MouseButton::Left, false), (MouseButton::Right, true)] {
        if is_mouse_button_pressed(btn) {
            evs.push(Ev::Down { x: mx, y: my, right });
        }
        if is_mouse_button_released(btn) {
            evs.push(Ev::Up { x: mx, y: my, right });
        }
    }
    // 滚轮缩放已关闭（缩放改到设置面板 F2）：这里不再产生 Wheel 事件。
    if is_key_pressed(KeyCode::Escape) {
        evs.push(Ev::Esc);
    }
    if is_key_pressed(KeyCode::F10) {
        evs.push(Ev::ResignKey);
    }
    if is_key_pressed(KeyCode::B) {
        evs.push(Ev::Key('b'));
    }
    if is_key_pressed(KeyCode::D) {
        evs.push(Ev::Key('d'));
    }
    if is_key_pressed(KeyCode::S) {
        evs.push(Ev::Key('s'));
    }
    // 数字键（编队）：Ctrl+数字 = 设、数字 = 选。
    let ctrl = is_key_down(KeyCode::LeftControl) || is_key_down(KeyCode::RightControl);
    if ctrl && is_key_pressed(KeyCode::A) {
        evs.push(Ev::CtrlA);
    }
    // C5：编队快捷键用物理键（Windows 上 Ctrl+数字不产生 WM_CHAR），同帧可多个。
    for code in [
        KeyCode::Key1,
        KeyCode::Key2,
        KeyCode::Key3,
        KeyCode::Key4,
        KeyCode::Key5,
        KeyCode::Key6,
        KeyCode::Key7,
        KeyCode::Key8,
        KeyCode::Key9,
        KeyCode::Key0,
    ] {
        if let Some(n) = group_key(code).filter(|n| *n != 0) {
            if is_key_pressed(code) {
                evs.push(if ctrl { Ev::CtrlNum(n) } else { Ev::Num(n) });
            }
        }
    }
    evs
}

/// 物理数字键 → 编队号（Key1..=Key9 → 1..=9，Key0 → 0；其它键 → None）。
fn group_key(code: KeyCode) -> Option<u8> {
    match code {
        KeyCode::Key1 => Some(1),
        KeyCode::Key2 => Some(2),
        KeyCode::Key3 => Some(3),
        KeyCode::Key4 => Some(4),
        KeyCode::Key5 => Some(5),
        KeyCode::Key6 => Some(6),
        KeyCode::Key7 => Some(7),
        KeyCode::Key8 => Some(8),
        KeyCode::Key9 => Some(9),
        KeyCode::Key0 => Some(0),
        _ => None,
    }
}

// ---- `--demo` 冒烟自检脚本（合成输入走同一条 on_event 路径）----

/// 资产校验：把烘焙精灵按 `k = zoom/64` 画成接触表存 BMP（`--sprite-sheet`）。
///
/// 只用于人工/CI 目视核对比例、锚点与朝向——与游戏内走同一套 `Sprites` 绘制。
fn save_sprite_sheet(dir: &std::path::Path, sprites: Option<&sprites::Sprites>) {
    let (w, h) = (1400u32, 1000u32);
    let rt = macroquad::texture::render_target(w, h);
    let mut cam = Camera2D::from_display_rect(Rect::new(0.0, 0.0, w as f32, h as f32));
    cam.render_target = Some(rt.clone());
    set_camera(&cam);
    clear_background(Color::new(0.05, 0.06, 0.07, 1.0));
    // 参考地面：等轴菱形格（1 格 = 64×32 @ k=1），用来核对脚底锚点。
    for gy in 0..14 {
        for gx in 0..20 {
            let (cx, cy) = (640.0, 300.0);
            let px = cx + (gx as f32 - gy as f32) * 32.0;
            let py = cy + (gx as f32 + gy as f32) * 16.0;
            if !(120.0..=700.0).contains(&py) {
                continue;
            }
            let dark = (gx + gy) % 2 == 0;
            let col = if dark { Color::new(0.10, 0.13, 0.09, 1.0) } else { Color::new(0.13, 0.16, 0.11, 1.0) };
            let pts = [
                Vec2::new(px, py),
                Vec2::new(px + 32.0, py + 16.0),
                Vec2::new(px, py + 32.0),
                Vec2::new(px - 32.0, py + 16.0),
            ];
            draw_triangle(pts[0], pts[1], pts[2], col);
            draw_triangle(pts[0], pts[2], pts[3], col);
        }
    }
    if let Some(sp) = sprites {
        // 上半区：建筑 —— 每个条目一行，8 个阵营（k=0.62）
        let kb = 0.62f32;
        let mut y = 40.0;
        for m in sprites::Sprites::all_meta().iter().filter(|m| m.dirs == 1) {
            let mut x = 24.0;
            for seat in 0..sprites::FACTIONS as u8 {
                sp.draw(m.key, seat, 0, 0, 0, x, y, kb);
                x += m.cell.0 * kb + 6.0;
            }
            y += m.cell.1 * kb + 8.0;
        }
        // 下半区：单位 —— 每个条目一行，8 个朝向（k=1，看投影与朝向）
        y += 16.0;
        for m in sprites::Sprites::all_meta().iter().filter(|m| m.dirs > 1) {
            let mut x = 24.0;
            for d in 0..sprites::FACTIONS as u8 {
                sp.draw(m.key, 0, d, 0, 0, x, y, 1.0);
                x += m.cell.0 + 6.0;
            }
            y += m.cell.1 + 10.0;
        }
    }
    set_default_camera();
    let img = rt.texture.get_texture_data();
    let path = dir.join("sprite_sheet.bmp");
    match save_bmp(&path, &img) {
        Ok(()) => trace(&format!("精灵接触表 {}", path.display())),
        Err(e) => trace(&format!("精灵接触表失败 {}: {e}", path.display())),
    }
}

/// 关键画面截图点（demo 步骤号, 文件名）：`--shot-dir` 时渲染到 RT 存 BMP。
const SHOT_STEPS: [(usize, &str); 5] = [
    (2, "shot_drag"),
    (5, "shot_menu"),
    (8, "shot_redghost"),
    (10, "shot_greenghost"),
    (13, "shot_select_all"),
];

/// 关键画面渲染到离屏 RT → 存 BMP（`--shot-dir` 冒烟取证；同一套绘制调用）。
fn render_shot(dir: &std::path::Path, name: &str, scene: &Scene, lang: l10n::Lang, cjk_font: Option<&Font>) {
    let (w, h) = (screen_width() as u32, screen_height() as u32);
    let rt = macroquad::texture::render_target(w, h);
    let mut cam = Camera2D::from_display_rect(Rect::new(0.0, 0.0, w as f32, h as f32));
    cam.render_target = Some(rt.clone());
    set_camera(&cam);
    render::draw(scene);
    ui::draw_sidebar(
        scene.obs,
        scene.rules,
        scene.map,
        scene.ore,
        &scene.ui.camera,
        scene.ui.slot,
        scene.ui.spectator,
        None,
        scene.ui.active_tab,
        scene.obs.map(|o| o.pending_placement.as_slice()).unwrap_or(&[]),
        lang,
        cjk_font,
        scene.sprites,
    );
    ui::draw_selection_panel(
        scene.obs,
        scene.rules,
        &scene.ui.selection,
        lang,
        cjk_font,
        scene.sprites,
    );
    ui::draw_message_bar(&scene.ui.status, lang, cjk_font);
    ui::draw_settings_button(scene.ui.settings_open, lang, cjk_font);
    ui::draw_settings_panel(scene.ui, lang, cjk_font);
    ui::draw_custom_cursor(scene.obs, scene.rules, scene.map, scene.ore, scene.ui);
    set_default_camera();
    let img = rt.texture.get_texture_data();
    let path = dir.join(format!("{name}.bmp"));
    match save_bmp(&path, &img) {
        Ok(()) => trace(&format!("截图 {}", path.display())),
        Err(e) => trace(&format!("截图失败 {}: {e}", path.display())),
    }
}

/// 存 24bit BMP（行序直接用 GL 读回的自底向上行；小端、行 4 字节对齐）。
fn save_bmp(path: &std::path::Path, img: &macroquad::texture::Image) -> std::io::Result<()> {
    let (w, h) = (img.width as usize, img.height as usize);
    let row_raw = w * 3;
    let row_pad = (4 - row_raw % 4) % 4;
    let row = row_raw + row_pad;
    let data_size = row * h;
    let mut out = Vec::with_capacity(54 + data_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data_size) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as u32).to_le_bytes());
    out.extend_from_slice(&(h as u32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_size as u32).to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in 0..h {
        let px = &img.bytes[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            out.push(px[x * 4 + 2]); // B
            out.push(px[x * 4 + 1]); // G
            out.push(px[x * 4]); // R
        }
        out.extend(std::iter::repeat(0u8).take(row_pad));
    }
    std::fs::write(path, out)
}

/// 时间线（毫秒, 步骤号）。每个画面状态留 ≥ 0.5s 可见窗口（截图用）。
const DEMO_TIMELINE: [(u64, u32); 17] = [
    (600, 0),
    (1000, 1),
    (1400, 2),
    (2600, 3),
    (3200, 4),
    (3800, 5),
    (4400, 6),
    (5200, 7),
    (5800, 8),
    (6800, 9),
    (7200, 10),
    (8200, 11),
    (8600, 12),
    (8800, 13),
    (9400, 14),
    (9600, 15),
    (10000, 16),
];

/// 产出第 `step` 步的合成事件（坐标按当前场景计算）。
fn demo_fire(
    step: usize,
    cfg: &Cfg,
    map: &MapData,
    rules: &Ruleset,
    ui: &UiState,
    obs: Option<&Observation>,
    screen: (f32, f32),
) -> Vec<Ev> {
    let me = |msg: &str| trace(&format!("demo[{step}] {msg}"));
    // 己方首个实体（世界格中心 + 屏幕坐标）。
    let own = obs.and_then(|o| o.entities.iter().find(|e| e.owner == cfg.slot));
    let (sw, sh) = screen;
    let center = (sw / 2.0, sh / 2.0);
    let ent_screen = own
        .map(|e| {
            let (cx, cy, w, h) = input::entity_cells(rules, e);
            ui.camera.world_to_screen(
                screen,
                cx as f32 + w as f32 / 2.0,
                cy as f32 + h as f32 / 2.0,
            )
        })
        .unwrap_or(center);
    match step {
        0 => {
            me("指针移到己方单位");
            vec![Ev::Move(ent_screen.0 - 120.0, ent_screen.1 - 120.0)]
        }
        1 => {
            me("按下左键起框选");
            vec![Ev::Down { x: ent_screen.0 - 120.0, y: ent_screen.1 - 120.0, right: false }]
        }
        2 => {
            me("拖到框选矩形右下角（画面：框选矩形）");
            vec![Ev::Move(ent_screen.0 + 140.0, ent_screen.1 + 140.0)]
        }
        3 => {
            me("松开左键 → 框选成立");
            vec![Ev::Up { x: ent_screen.0 + 140.0, y: ent_screen.1 + 140.0, right: false }]
        }
        4 => {
            me("D = 部署选中 MCV");
            vec![Ev::Key('d')]
        }
        5 => {
            me("B = 打开建造菜单（画面：菜单 + HUD + 小地图）");
            vec![Ev::Key('b')]
        }
        6 => {
            me("指针悬停建造菜单建筑条目");
            let rows = input::menu_rows(rules);
            let row = rows
                .iter()
                .find(|(item, _)| {
                    rules
                        .items
                        .get(item)
                        .map(|d| d.is_structure())
                        .unwrap_or(false)
                })
                .map(|(_, r)| *r)
                .unwrap_or((0.0, 0.0, 10.0, 10.0));
            vec![Ev::Move(row.0 + 10.0, row.1 + 10.0)]
        }
        7 => {
            me("点条目 → Build + 放置模式（菜单自动关）");
            let (x, y) = ui.cursor;
            vec![
                Ev::Down { x, y, right: false },
                Ev::Up { x, y, right: false },
            ]
        }
        8 => {
            me("指针移到己方单位格（被占 = 非法放置格，画面：红框）");
            vec![Ev::Move(ent_screen.0, ent_screen.1)]
        }
        9 => {
            me("左键非法格 → 拒绝、不发指令");
            let (x, y) = ui.cursor;
            vec![
                Ev::Down { x, y, right: false },
                Ev::Up { x, y, right: false },
            ]
        }
        10 => {
            me("移到合法空格（画面：绿框）");
            let at = demo_legal_cell(map, rules, obs, cfg.slot, ui, screen);
            let (px, py) = ui.camera.world_to_screen(screen, at.0 + 0.5, at.1 + 0.5);
            vec![Ev::Move(px, py)]
        }
        11 => {
            me("左键合法格 → Place 指令");
            let (x, y) = ui.cursor;
            vec![
                Ev::Down { x, y, right: false },
                Ev::Up { x, y, right: false },
            ]
        }
        12 => {
            me("按下左键起大框选（全选己方）");
            vec![Ev::Down { x: sw * 0.15, y: sh * 0.2, right: false }]
        }
        13 => {
            me("拖到大框选右下角（画面：框选矩形）");
            vec![Ev::Move(sw * 0.85, sh * 0.8)]
        }
        14 => {
            me("松开左键 → 全选己方");
            vec![Ev::Up { x: sw * 0.85, y: sh * 0.8, right: false }]
        }
        15 => {
            me("左键点空地 → Move 指令（多单位散开）");
            let (px, py) = ui.camera.world_to_screen(screen, map.w as f32 / 2.0, 2.5);
            vec![
                Ev::Down { x: px, y: py, right: false },
                Ev::Up { x: px, y: py, right: false },
            ]
        }
        16 => {
            me("F10 = 投降（画面：终局横幅）");
            vec![Ev::ResignKey]
        }
        _ => {
            me("结束");
            Vec::new()
        }
    }
}

/// 找一个屏幕上可见、放置合法的空格（demo 放置用）。
fn demo_legal_cell(
    map: &MapData,
    rules: &Ruleset,
    obs: Option<&Observation>,
    slot: PlayerId,
    ui: &UiState,
    screen: (f32, f32),
) -> (f32, f32) {
    let ents = obs.map(|o| o.entities.as_slice()).unwrap_or(&[]);
    for dy in -10i32..10 {
        for dx in -10i32..10 {
            let base = ui.camera.screen_to_world(screen, screen.0 / 2.0, screen.1 / 2.0);
            let (cx, cy) = (base.0.floor() as i32 + dx, base.1.floor() as i32 + dy);
            let at = protocol::GridPos { x: cx, y: cy };
            if input::placement_ok(map, rules, ents, slot, 2, &at) {
                let (px, py) = ui.camera.world_to_screen(screen, cx as f32 + 0.5, cy as f32 + 0.5);
                if px > 40.0 && px < screen.0 - 240.0 && py > 40.0 && py < screen.1 - 60.0 {
                    return (cx as f32, cy as f32);
                }
            }
        }
    }
    (1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_replay_worker_died_msg_is_formatted() {
        for lang in [l10n::Lang::Zh, l10n::Lang::En] {
            let msg = replay_worker_died_msg(lang);
            assert!(!msg.contains("{0}"), "错误模板必须已格式化: {msg}");
            assert!(
                msg.contains(l10n::ui(lang, "replay_worker_died")),
                "应包含可读原因: {msg}"
            );
        }
    }

    #[test]
    fn test_replay_cli_arg_sets_spectator_and_disables_menu() {
        let args: Vec<String> = ["--replay", "out/matches/a.match.json"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let cfg = parse_args_from(&args).expect("parse --replay");
        assert_eq!(cfg.replay, Some(PathBuf::from("out/matches/a.match.json")));
        assert!(cfg.spectator);
        assert!(!cfg.menu);
        assert_eq!(cfg.slot, menu::SPECTATOR_SLOT);
    }

    #[test]
    fn test_group_key_mapping() {
        assert_eq!(group_key(KeyCode::Key1), Some(1));
        assert_eq!(group_key(KeyCode::Key2), Some(2));
        assert_eq!(group_key(KeyCode::Key3), Some(3));
        assert_eq!(group_key(KeyCode::Key4), Some(4));
        assert_eq!(group_key(KeyCode::Key5), Some(5));
        assert_eq!(group_key(KeyCode::Key6), Some(6));
        assert_eq!(group_key(KeyCode::Key7), Some(7));
        assert_eq!(group_key(KeyCode::Key8), Some(8));
        assert_eq!(group_key(KeyCode::Key9), Some(9));
        assert_eq!(group_key(KeyCode::Key0), Some(0));
        assert_eq!(group_key(KeyCode::A), None);
    }
}

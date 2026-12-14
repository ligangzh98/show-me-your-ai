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
mod input;
mod l10n;
mod menu;
mod render;
mod sprites;
mod sprites_meta;
mod terrain;
mod ui;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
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
    EndStateView, Handshake, Observation, OutcomeView, PlayerCommand, PlayerId, ReasonView, Role,
    VerdictView, COORD_SCALE, HP_SCALE, MONEY_SCALE,
};

mod llm;

use input::{Camera, Ev, Facings, UiState, View};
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

/// 「敌军来袭」的判定半径（格）：敌方作战单位进入己方任意实体这么近才播报。
const THREAT_RADIUS: f32 = 8.0;

/// 客户端配置（命令行）。
struct Cfg {
    /// TCP 宿主地址（`None` = `--embedded` 内嵌宿主）。
    connect_addr: Option<String>,
    /// 显式 `--embedded`（内嵌宿主）。
    embedded: bool,
    /// 启动器菜单模式（无参数时的默认行为）。
    menu: bool,
    /// `--quick`：跳过菜单，用默认配置直接开局（第一张地图 / 官方 AI / 随机种子 / 1×）。
    quick: bool,
    /// 初始游戏速度（千分比）：启动器把它同时传给宿主 `--speed` 与 UI 显示。
    initial_speed_permille: u64,
    /// 地图 TOML（同数据根 `factions/first.toml` 装规则表）。
    map: PathBuf,
    /// 席位。
    slot: PlayerId,
    /// 队伍映射（比赛配置；空 = 按地图席位数 FFA）。
    teams: TeamAssignment,
    /// 旁观（只读）。
    spectator: bool,
    /// 内嵌宿主种子。
    seed: u64,
    /// 内嵌宿主 echo 对手席位数。
    echo_bots: u8,
    /// 冒烟自检脚本。
    demo: bool,
    /// 冒烟截图目录（`--shot-dir`：关键画面状态渲染到 RT 存 BMP；缺省关闭）。
    shot_dir: Option<PathBuf>,
    /// 精灵校验图目录（`--sprite-sheet`：把烘焙精灵画成一张接触表后退出）。
    sprite_sheet: Option<PathBuf>,
    /// 本地 AI 代打的本局参数（`None` = 我自己玩）。
    llm: Option<menu::LlmLaunch>,
    /// 旁观时侧栏显示哪一席的经济（本地 AI 模式 = AI 席位；`None` = 列表第一席）。
    economy_seat: Option<PlayerId>,
}

fn usage() -> &'static str {
    "用法: client                       # 无参数 = 启动器菜单（选地图/对手/种子/速度，一键开局）\n\
     \tclient [--connect <host:port> | --embedded] [--map <map.toml>] [--slot <u8>]\n\
     \t[--spectate] [--teams 0,1,1,1,1] [--seed <u64>] [--echo-bots <n>] [--demo] [--shot-dir <dir>]\n\
     \t[--sprite-sheet <dir>]\n\
     \t--connect 走 TCP 连宿主；--embedded 内嵌宿主（调试用）；--quick 跳过菜单直接开局。\n\
     \t键位: 左键拖拽=框选 左键点地=移动/攻击 右键=取消选中 B=建造菜单 D=部署 Esc=取消/设置 F10=投降\n\
     \t\tCtrl+1..9=设编队 1..9=选编队 方向键=平移 滚轮=缩放 小地图点击=跳转"
}

fn parse_args() -> Result<Cfg, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
        sprite_sheet: None,
        llm: None,
        economy_seat: None,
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
            "--quick" => {
                cfg.quick = true;
                i += 1;
            }
            // 值旗标：指针前进 2。
            "--connect" | "--map" | "--slot" | "--seed" | "--echo-bots" | "--shot-dir"
            | "--sprite-sheet" => {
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
    // 旁观缺省席位 8（避免与参赛席位 0/1 撞号）。
    if cfg.spectator && !slot_set {
        cfg.slot = 8;
    }
    // 无参数（既没 --connect 也没 --embedded/--demo）= 启动器菜单。
    cfg.menu = cfg.connect_addr.is_none() && !cfg.embedded && !cfg.demo && cfg.sprite_sheet.is_none();
    Ok(cfg)
}

/// 客户端网络面：观察帧（最新帧覆盖）、终局、断线标记、指令通道。
struct Net {
    /// 本地 AI Bot 的 stdout 摘要（最近若干行）。
    ai_lines: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// Bot 掉线原因（`Some` = 已掉线）。
    ai_dead: Arc<Mutex<Option<String>>>,
    /// Bot 每轮发来的「当前建造/生产状态」（`[Q] …` 行）。
    ai_status: Arc<Mutex<Option<String>>>,
    obs: Arc<Mutex<Option<Observation>>>,
    end: Arc<Mutex<Option<EndState>>>,
    closed: Arc<AtomicBool>,
    cmd_tx: Sender<PlayerCommand>,
    /// 启动器拉起的子进程（宿主 / 对手 Bot）：留着句柄，失败时能杀掉。
    children: Vec<Child>,
}

fn trace(msg: &str) {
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
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("client: {e}\n{}", usage());
            return ExitCode::FAILURE;
        }
    };
    let mut conf = Conf {
        window_title: if cfg.menu {
            "RA2-like RTS — 启动器".to_string()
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

    // 资产校验模式：把烘焙精灵画成接触表存 BMP 后退出（不需要连接宿主）。
    if let Some(dir) = &cfg.sprite_sheet {
        let sprites = sprites::Sprites::load();
        save_sprite_sheet(dir, sprites.as_ref());
        return;
    }

    if cfg.menu {
        // 启动器：菜单 → 拉宿主/对手 → 连接 → 进游戏。启动失败回到菜单（带错误提示）。
        let mut err: Option<String> = None;
        // `--quick`：先试一次默认配置（失败则回菜单让用户改）。
        let mut pending: Option<menu::Launch> = cfg.quick.then(menu::default_launch);
        loop {
            let launch = match pending.take() {
                Some(l) => l,
                None => match menu::run(cjk_font.as_ref(), lang, err.take()).await {
                    Some(l) => l,
                    None => return,
                },
            };
            match prepare_game(launch) {
                Ok((cfg, map, rules, net)) => {
                    run(cfg, map, rules, net, cjk_font, lang).await;
                    return;
                }
                Err(e) => {
                    eprintln!("client: {e}");
                    err = Some(e);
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

    run(cfg, map, rules, net, cjk_font, lang).await;
}

/// 同目录（或 `target/release`）里找可执行文件：`cargo run` 与直接跑二进制都成立。
fn resolve_bin(name: &str) -> Option<std::path::PathBuf> {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(dir) = exe_dir {
        let p = dir.join(name);
        if p.exists() {
            return Some(p);
        }
    }
    for cand in [format!("target/release/{name}"), format!("target/debug/{name}")] {
        let p = std::path::PathBuf::from(&cand);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn kill_children(children: &mut [Child]) {
    for c in children.iter_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// 启动器开局：拉 `tcp_host` + 对手 Bot（子进程），再作为本席位连上去。
///
/// 席位分两种：**我自己玩** = 真人席位（1v1 是 1，5 席是 0）；
/// **本地 AI 代打** = 客户端改为旁观席位 8，替身 Bot 坐真人席位。
/// 失败时把子进程全部杀掉并把错误文本交回菜单（用户改配置重试），绝不半开一局。
fn prepare_game(launch: menu::Launch) -> Result<(Cfg, MapData, Ruleset, Net), String> {
    let (map, rules) = load_data(&launch.map)
        .map_err(|e| format!("装载数据表失败: {e}（--map 需要 <root>/maps/<name>.toml）"))?;
    let addr = format!("127.0.0.1:{}", launch.port);
    let map_arg = launch
        .map
        .to_str()
        .ok_or_else(|| "地图路径非 UTF-8".to_string())?
        .to_string();
    let log_arg = launch
        .log_path
        .to_str()
        .ok_or_else(|| "日志路径非 UTF-8".to_string())?
        .to_string();
    if let Some(dir) = launch.log_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建日志目录失败: {e}"))?;
    }

    let host_bin = resolve_bin("tcp_host").ok_or_else(|| {
        "找不到 tcp_host：请先 `cargo build --release --workspace`（或用 scripts/play.sh）".to_string()
    })?;
    let mode = launch.mode;
    let teams = mode.teams();
    let seats = mode.seats().to_string();
    let teams_csv = teams
        .as_slice()
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut children: Vec<Child> = Vec::new();
    let host = Command::new(&host_bin)
        .arg("--listen")
        .arg(&addr)
        .arg("--seats")
        .arg(&seats)
        .arg("--teams")
        .arg(&teams_csv)
        .arg("--seed")
        .arg(launch.seed.to_string())
        .arg("--ticks")
        .arg("24000")
        .arg("--log")
        .arg(&log_arg)
        .arg("--map")
        .arg(&map_arg)
        .arg("--speed")
        .arg(format!("{:.2}", launch.speed_permille as f64 / 1000.0))
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("启动 tcp_host 失败: {e}"))?;
    children.push(host);

    // 席位：本地 AI 代打 = 旁观席位 8（替身 Bot 坐真人席位）；否则真人自己坐。
    let llm_mode = launch.my_seat == menu::MySeat::LocalAi;
    let (my_slot, my_role) = if llm_mode {
        (8u8, Role::Spectator)
    } else {
        (mode.human_slot(), Role::Player)
    };
    // 作为本席位连接（同一条公开握手；重试直到宿主监听就绪）。
    let hs = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        teams: teams.as_slice().to_vec(),
        slot: my_slot,
        role: my_role,
    };
    let mut last = String::new();
    let mut conn = None;
    for _ in 0..150 {
        if let Some(st) = children.iter_mut().find_map(|c| match c.try_wait() {
            Ok(Some(s)) => Some(s),
            _ => None,
        }) {
            kill_children(&mut children);
            return Err(format!("子进程提前退出（{st}）"));
        }
        match connect(&addr, &hs) {
            Ok(c) => {
                conn = Some(c);
                break;
            }
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let Some(conn) = conn else {
        kill_children(&mut children);
        return Err(format!("连接宿主失败: {last}"));
    };

    // **先连上宿主再拉对手**：大图宿主启动更慢，若同时拉起对手，对手
    // 可能比宿主先监听而连接被拒（一次性进程直接退出）。
    // 1v1 可选手 Python 示例；5 席模式拉起 4 个官方 AI。
    let official_bin = || {
        resolve_bin("official")
            .ok_or_else(|| "找不到 official：请先 `cargo build --release --workspace`".to_string())
    };
    if mode == menu::GameMode::Duel && launch.opponent == menu::Opponent::PythonDemo {
        let meta = launch.log_path.with_extension("handshake.json");
        let meta_arg = meta
            .to_str()
            .ok_or_else(|| "meta 路径非 UTF-8".to_string())?
            .to_string();
        for _ in 0..60 {
            if meta.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let child = Command::new("python3")
            .arg("bots/examples/python_miner/main.py")
            .arg("--addr")
            .arg(&addr)
            .arg("--slot")
            .arg("0")
            .arg("--meta")
            .arg(&meta_arg)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("启动 python3 失败: {e}"))?;
        children.push(child);
    } else {
        let bin = official_bin()?;
        for slot in mode.bot_slots() {
            let child = Command::new(&bin)
                .arg("--addr")
                .arg(&addr)
                .arg("--slot")
                .arg(slot.to_string())
                .arg("--map")
                .arg(&map_arg)
                .arg("--level")
                .arg(launch.ai_level.cli())
                .arg("--teams")
                .arg(&teams_csv)
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| format!("启动 official 失败: {e}"))?;
            children.push(child);
        }
    }

    if let Some(st) = children.iter_mut().skip(1).find_map(|c| match c.try_wait() {
        Ok(Some(st)) => Some(st),
        _ => None,
    }) {
        kill_children(&mut children);
        return Err(format!("对手 Bot 启动失败（{st}）"));
    }

    // 本地 AI：再拉起替身 Bot，并确认对局真的推起来了（看门狗 20 s）。
    if let (menu::MySeat::LocalAi, Some(llm)) = (&launch.my_seat, &launch.llm) {
        let meta = launch.log_path.with_extension("handshake.json");
        let stem = launch
            .log_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("match");
        let bot_log = PathBuf::from("out/llm").join(format!("{stem}.log"));
        let mut bot = match spawn_ai_bot(&addr, &meta, &launch.map, llm, &bot_log) {
            Ok(c) => c,
            Err(e) => {
                kill_children(&mut children);
                return Err(e);
            }
        };
        let bot_stdout = bot.stdout.take();
        children.push(bot);
        let mut net = spawn_io(conn);
        if let Some(out) = bot_stdout {
            pump_ai_stdout(
                out,
                net.ai_lines.clone(),
                net.ai_dead.clone(),
                net.ai_status.clone(),
            );
        }
        if let Err(e) = wait_first_frame(&net, &mut children, &bot_log) {
            kill_children(&mut children);
            return Err(e);
        }
        net.children = children;
        trace(&format!(
            "开局: 本地 AI 代打（Bot 席位 {}，旁观 {addr}，{}）",
            mode.human_slot(),
            mode.label(true)
        ));
        let cfg = Cfg {
            connect_addr: Some(addr),
            embedded: false,
            menu: false,
            quick: false,
            initial_speed_permille: launch.speed_permille,
            map: launch.map,
            slot: 8,
            teams,
            spectator: true,
            seed: launch.seed,
            echo_bots: 0,
            demo: false,
            shot_dir: None,
            sprite_sheet: None,
            llm: Some(llm.clone()),
            economy_seat: Some(mode.human_slot()),
        };
        return Ok((cfg, map, rules, net));
    }

    trace(&format!(
        "开局: TCP 已连接 {addr}（席位 {} / {}，{map_arg}）",
        mode.human_slot(),
        mode.label(true)
    ));

    let mut net = spawn_io(conn);
    net.children = children;
    let cfg = Cfg {
        connect_addr: Some(addr),
        embedded: false,
        menu: false,
        quick: false,
        initial_speed_permille: launch.speed_permille,
        map: launch.map,
        slot: mode.human_slot(),
        teams,
        spectator: false,
        seed: launch.seed,
        echo_bots: 0,
        demo: false,
        shot_dir: None,
        sprite_sheet: None,
        llm: None,
        economy_seat: None,
    };
    Ok((cfg, map, rules, net))
}

/// 把 Bot 的 stdout 逐行搬进面板缓冲；EOF 即视为掉线。
fn pump_ai_stdout(
    out: std::process::ChildStdout,
    lines: Arc<Mutex<std::collections::VecDeque<String>>>,
    dead: Arc<Mutex<Option<String>>>,
    status: Arc<Mutex<Option<String>>>,
) {
    thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let reader = BufReader::new(out);
        for line in reader.lines() {
            match line {
                Ok(l) => {
                    if l.starts_with("[Q] ") {
                        // 状态行常驻面板顶部，不进滚动历史。
                        if let Ok(mut st) = status.lock() {
                            *st = Some(l);
                        }
                    } else if let Ok(mut q) = lines.lock() {
                        ui::push_ai_line(&mut q, l);
                    }
                }
                Err(_) => break,
            }
        }
        if let Ok(mut d) = dead.lock() {
            *d = Some("进程已退出".to_string());
        }
    });
}

/// 拉起本地 AI 替身 Bot（密钥走环境变量，不进 argv）。
fn spawn_ai_bot(
    addr: &str,
    meta: &Path,
    map: &Path,
    llm: &menu::LlmLaunch,
    log: &Path,
) -> Result<Child, String> {
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建 AI 日志目录失败：{e}"))?;
    }
    let meta_arg = meta.to_str().ok_or_else(|| "meta 路径非 UTF-8".to_string())?;
    let map_arg = map.to_str().ok_or_else(|| "地图路径非 UTF-8".to_string())?;
    let log_arg = log.to_str().ok_or_else(|| "AI 日志路径非 UTF-8".to_string())?;
    let args = llm::llm_bot_argv(
        addr,
        meta_arg,
        map_arg,
        &llm.base_url,
        &llm.model,
        llm.cadence_secs,
        log_arg,
    );
    let mut cmd = Command::new("python3");
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (k, v) in llm::check_env(&llm.api_key) {
        cmd.env(k, v);
    }
    cmd.spawn()
        .map_err(|e| format!("启动本地 AI Bot 失败（找不到 python3？）：{e}"))
}

/// Bot 日志尾巴（失败时进错误信息；读不到就空串）。
fn bot_log_tail(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(t) if !t.trim().is_empty() => format!("；Bot 日志：{}", llm::tail_lines(&t, 3)),
        _ => String::new(),
    }
}

/// 开局看门狗：等 `tick >= 1` 的第一帧；20 s 没等到（或子进程退出）就报错。
fn wait_first_frame(net: &Net, children: &mut [Child], bot_log: &Path) -> Result<(), String> {
    let start = Instant::now();
    loop {
        let saw = net
            .obs
            .lock()
            .ok()
            .and_then(|o| o.as_ref().map(|x| x.tick >= 1))
            .unwrap_or(false);
        if saw {
            return Ok(());
        }
        let exit = children.iter_mut().find_map(|c| match c.try_wait() {
            Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
            _ => None,
        });
        match llm::watch_verdict(start.elapsed(), false, exit) {
            llm::WatchVerdict::Continue => thread::sleep(Duration::from_millis(100)),
            llm::WatchVerdict::Timeout => {
                return Err(format!(
                    "本地 AI 在 20 秒内没有把对局推起来{}",
                    bot_log_tail(bot_log)
                ))
            }
            llm::WatchVerdict::ChildExited(code) => {
                return Err(format!(
                    "子进程提前退出（{code}）：本地 AI 没连上宿主{}",
                    bot_log_tail(bot_log)
                ))
            }
        }
    }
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
        children: Vec::new(),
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
fn spawn_io(mut conn: Connection) -> Net {
    let obs_slot: Arc<Mutex<Option<Observation>>> = Arc::new(Mutex::new(None));
    let end_slot: Arc<Mutex<Option<EndState>>> = Arc::new(Mutex::new(None));
    let closed = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel::<PlayerCommand>();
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
    Net {
        ai_lines: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        ai_dead: Arc::new(Mutex::new(None)),
        ai_status: Arc::new(Mutex::new(None)),
        obs: obs_slot,
        end: end_slot,
        closed,
        cmd_tx,
        children: Vec::new(),
    }
}

/// 游戏主循环（macroquad 帧循环）。
async fn run(
    cfg: Cfg,
    map: MapData,
    rules: Ruleset,
    mut net: Net,
    cjk_font: Option<Font>,
    lang: l10n::Lang,
) {
    let mut ui = UiState::new(
        cfg.slot,
        cfg.spectator,
        Camera { x: map.w as f32 / 2.0, y: map.h as f32 / 2.0, zoom: 48.0 },
    );
    let mut facings = Facings::default();
    // 炮塔朝向缓存（观察面只在「有目标」时下发，没目标沿用上次）
    let mut turrets = crate::input::Turrets::default();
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
    let mut seen: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    let mut prev: std::collections::BTreeMap<u64, (u8, i64, bool)> = std::collections::BTreeMap::new();
    let mut last_damage_sfx = Instant::now() - std::time::Duration::from_secs(10);
    let mut low_power_announced = false;
    let mut last_incoming_sfx = Instant::now() - std::time::Duration::from_secs(10);
    // 当前进入「威胁圈」的敌方作战单位（只有新进入的才播「敌军来袭」）。
    let mut threat_ids: std::collections::BTreeSet<u64> = Default::default();
    let mut last_nofunds_sfx = Instant::now() - std::time::Duration::from_secs(20);
    let mut last_shot_sfx = Instant::now() - std::time::Duration::from_secs(5);
    let mut last_harvest_sfx = Instant::now() - std::time::Duration::from_secs(5);
    let mut last_build_sfx = Instant::now() - std::time::Duration::from_secs(5);
    let mut prev_funds: Option<i64> = None;
    let mut announced_end = false;
    // 左侧 AI 决策栏的视图锚点：`None` = 跟随最新；`Some(end)` = 历史视图的底部行号。
    let mut ai_view_end: Option<usize> = None;
    let mut last_obs: Option<Observation> = None;
    // 矿脉剩余储量（行主序）：初值取静态地图，之后每帧由观察面 `Observation::ore` 覆盖。
    let mut ore_now: Vec<u32> = map.ore.clone();
    // 实体显示坐标（格，浮点）：对权威位置做指数平滑（纯渲染，不参与模拟）。
    let mut disp: std::collections::BTreeMap<u64, (f32, f32)> = std::collections::BTreeMap::new();
    let mut framed_once = false;
    let mut shot_banner_done = false;
    let demo_start = Instant::now();
    let mut demo_next: usize = 0;

    loop {
        // 光标：只在「窗口前台 + 指针在窗内 + 没有模态面板」时隐藏系统光标并自绘；
        // 其余情况（设置面板 / 指针移出窗口 / 切去别的 app）**还回系统光标**，
        // 否则全局隐藏会让别的软件都没有鼠标指针。
        let custom_cursor = !ui.settings_open && pointer_in_window();
        show_mouse(!custom_cursor);
        // F2 = 设置面板开关（游戏速度）。
        if is_key_pressed(KeyCode::F2) {
            ui.settings_open = !ui.settings_open;
            ui.quit_armed = false;
        }
        // 音频通道开关（设置 → 音频；音频层只做播放门控，不含模拟语义）。
        if let Some(a) = sfx.as_ref() {
            a.set_channels(ui.audio_master, ui.audio_eva, ui.audio_build);
        }
        // 1. 取最新观察帧（权威状态唯一来源）。
        if let Some(o) = net.obs.lock().expect("obs 锁").take() {
            // 终局帧：最后一条观察携带 EndState（TCP/内嵌同口径），客户端
            // 不必只看到 CONNECTION CLOSED。
            if let Some(wire) = &o.end_state {
                *net.end.lock().expect("end 锁") = Some(end_from_wire(wire));
            }
            // 矿脉储量以观察面为准（稀疏列表 → 行主序缓冲；采空格自然归零）。
            for v in ore_now.iter_mut() {
                *v = 0;
            }
            for cell in &o.ore {
                let idx = cell.y as usize * map.w as usize + cell.x as usize;
                if let Some(slot) = ore_now.get_mut(idx) {
                    *slot = cell.amount.min(u32::MAX as u64) as u32;
                }
            }
            // 多席位：自己已出局 → 停止发指令并显示 DEFEAT（1v4/FFA；1v1 走终局横幅）。
            // 只对 ≥3 席（1v4/FFA）用失败覆盖层；1v1 保留终局横幅（不改变既有手感）。
            if ui.defeated.is_none() && !cfg.spectator && cfg.teams.len() > 2 {
                if let Some(r) = ui::own_elimination(&o, cfg.slot) {
                    ui.defeated = Some(r);
                    ui.spectator = true;
                }
            }
            last_obs = Some(o);
        }
        let screen = (screen_width(), screen_height());
        if let Some(obs) = &last_obs {
            ui.sync(obs.tick, &obs.entities, &obs.pending_placement, &rules);
            if !framed_once {
                framed_once = true;
                if !cfg.spectator {
                    if let Some(e) = obs.entities.iter().find(|e| e.owner == cfg.slot) {
                        let (cx, cy, w, h) = input::entity_cells(&rules, e);
                        ui.camera.x = cx as f32 + w as f32 / 2.0;
                        ui.camera.y = cy as f32 + h as f32 / 2.0;
                    }
                }
                ui.camera.clamp_to_map(map.w, map.h, screen);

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

        // 侧栏交互（页签 / 雷达 / 图标）——在借用 scene 之前处理，且**不**落到世界点击。
        let mut sidebar_consumed = false;
        // 选中面板：建筑「维修 / 出售」按钮（面板在游戏区，必须在世界点击前消费）。
        if is_mouse_button_pressed(MouseButton::Left) {
            if let (Some(obs), Some(&id)) = (last_obs.as_ref(), ui.selection.first()) {
                if let Some(e) = obs.entities.iter().find(|e| e.id == id) {
                    let is_building = rules
                        .items
                        .get(&e.kind)
                        .map(|d| d.category == engine::ruleset::ItemCategory::Building)
                        .unwrap_or(false);
                    if is_building && e.owner == ui.slot {
                        let (mx, my) = mouse_position();
                        let inside = |r: (f32, f32, f32, f32)| {
                            mx >= r.0 && mx <= r.0 + r.2 && my >= r.1 && my <= r.1 + r.3
                        };
                        let (rr, sr) = ui::selection_action_rects();
                        if inside(rr) {
                            for cmd in ui.set_repair(id, !e.repairing) {
                                trace(&format!("→ 指令 seq {} {:?}", cmd.seq, cmd.kind));
                                if let Some(a) = sfx.as_ref() {
                                    a.sfx(&a.click);
                                }
                                let _ = net.cmd_tx.send(cmd);
                            }
                            sidebar_consumed = true;
                        } else if inside(sr) {
                            for cmd in ui.sell(id) {
                                trace(&format!("→ 指令 seq {} {:?}", cmd.seq, cmd.kind));
                                if let Some(a) = sfx.as_ref() {
                                    a.sfx(&a.click);
                                }
                                let _ = net.cmd_tx.send(cmd);
                            }
                            sidebar_consumed = true;
                        }
                    }
                }
            }
        }
        // 设置面板：打开时**优先**吃掉左键（面板外点击 = 关闭，不穿透到世界/侧栏）。
        let mut settings_consumed = false;
        if is_mouse_button_pressed(MouseButton::Left) && ui.settings_open {
            let (mx, my) = mouse_position();
            let inside = |r: (f32, f32, f32, f32)| mx >= r.0 && mx <= r.0 + r.2 && my >= r.1 && my <= r.1 + r.3;
            let mut handled = false;
            // 页签（游戏 / 音频）
            for (i, r) in ui::settings_tab_rects() {
                if inside(r) {
                    ui.settings_page = i;
                    ui.quit_armed = false;
                    handled = true;
                    break;
                }
            }
            if !handled && ui.settings_page == 0 {
                // 「退出游戏」：点一次进入确认态，再点一次才真的退出（防误触）。
                if inside(ui::quit_button_rect()) {
                    handled = true;
                    if ui.quit_armed {
                        trace("退出游戏（用户确认）——收尾：杀掉宿主与 AI 子进程");
                        // 显式退出时把子进程收干净；否则 Bot 的 stdout 会被截断成
                        // BrokenPipe 堆栈，宿主还要靠「席位掉线」才能结束。
                        kill_children(&mut net.children);
                        std::process::exit(0);
                    }
                    ui.quit_armed = true;
                    ui.status = "再点一次「退出游戏」确认".into();
                }
                if !handled {
                    for (permille, r) in ui::speed_button_rects() {
                        if inside(r) {
                            handled = true;
                            for cmd in ui.set_speed(permille) {
                                trace(&format!("→ 指令 seq {} 游戏速度 {}‰", cmd.seq, permille));
                                if let Some(a) = sfx.as_ref() {
                                    a.sfx(&a.click);
                                }
                                let _ = net.cmd_tx.send(cmd);
                            }
                            break;
                        }
                    }
                }
                if !handled {
                    // 缩放（本地渲染参数，不需要指令）：设置面板里的四档
                    for (zoom, r) in ui::zoom_button_rects() {
                        if inside(r) {
                            handled = true;
                            ui.camera.zoom = zoom;
                            ui.camera.clamp_to_map(map.w, map.h, screen);
                            if let Some(a) = sfx.as_ref() {
                                a.sfx(&a.click);
                            }
                            break;
                        }
                    }
                }
            } else if !handled {
                // 音频页三个开关（立即生效，无需保存）
                for (i, r) in ui::audio_toggle_rects() {
                    if inside(r) {
                        handled = true;
                        match i {
                            0 => ui.audio_master = !ui.audio_master,
                            1 => ui.audio_build = !ui.audio_build,
                            _ => ui.audio_eva = !ui.audio_eva,
                        }
                        let on = match i {
                            0 => ui.audio_master,
                            1 => ui.audio_build,
                            _ => ui.audio_eva,
                        };
                        ui.status = format!(
                            "{}：{}",
                            match i {
                                0 => "总音效",
                                1 => "建造音效",
                                _ => "EVA 播报",
                            },
                            if on { "开" } else { "关" }
                        );
                        if let Some(a) = sfx.as_ref() {
                            a.sfx(&a.click);
                        }
                        break;
                    }
                }
            }
            if handled {
                ui.quit_armed = ui.quit_armed && ui.settings_page == 0;
            } else if !inside(ui::settings_button_rect()) {
                ui.settings_open = false;
                ui.quit_armed = false;
            }
            settings_consumed = true;
        }
        if is_mouse_button_pressed(MouseButton::Left) {
            let (mx, my) = mouse_position();
            let inside = |r: (f32, f32, f32, f32)| mx >= r.0 && mx <= r.0 + r.2 && my >= r.1 && my <= r.1 + r.3;
            let mut consumed = false;
            // 侧栏底部「设置」按钮
            if inside(ui::settings_button_rect()) {
                ui.settings_open = !ui.settings_open;
                consumed = true;
            }
            for (i, r) in ui::tab_rects().iter().enumerate() {
                if inside(*r) {
                    ui.active_tab = i;
                    consumed = true;
                }
            }
            // 雷达点击 = 相机跳转（旁观也允许）
            if !consumed {
                let r = ui::radar_rect();
                if inside(r) {
                    let gx = ((mx - r.0) / r.2 * map.w as f32).clamp(0.0, map.w as f32);
                    let gy = ((my - r.1) / r.3 * map.h as f32).clamp(0.0, map.h as f32);
                    ui.camera.x = gx;
                    ui.camera.y = gy;
                    ui.camera.clamp_to_map(map.w, map.h, screen);
                    consumed = true;
                }
            }
            // 图标格 = 点选条目（与 B 菜单同一路径）；不可建造 → 只提示，不发指令
            if !consumed {
                let hits: Vec<_> = ui::icon_rects(&rules, ui.active_tab)
                    .into_iter()
                    .filter(|(_, r)| inside(*r))
                    .collect();
                if let Some((item, _)) = hits.first().copied() {
                    let (ok, why) = ui::can_enqueue(last_obs.as_ref(), &rules, ui.slot, item);
                    let ready = last_obs
                        .as_ref()
                        .map(|o| o.pending_placement.contains(&item))
                        .unwrap_or(false);
                    if ok || ready || ui::icon_rects(&rules, ui.active_tab).is_empty() {
                        let pend: Vec<u32> = last_obs.as_ref().map(|o| o.pending_placement.clone()).unwrap_or_default();
            let view = View { entities: last_obs.as_ref().map(|o| o.entities.as_slice()).unwrap_or(&[]), map: &map, ore: &ore_now, pending: &pend, rules: &rules, screen };
                        for cmd in ui.pick_item(&view, item) {
                            if let Some(a) = sfx.as_ref() {
                                a.sfx(&a.click);
                            }
                            let _ = net.cmd_tx.send(cmd);
                        }
                    } else {
                        ui.status = format!("不可建造：{why}");
                    }
                    consumed = true;
                }
            }
            sidebar_consumed = consumed;
        }

        // 右键侧栏图标 = 取消该类别最后一条生产（退款按剩余进度）
        if is_mouse_button_pressed(MouseButton::Right) {
            let (mx, my) = mouse_position();
            let inside = |r: (f32, f32, f32, f32)| mx >= r.0 && mx <= r.0 + r.2 && my >= r.1 && my <= r.1 + r.3;
            let hit = ui::icon_rects(&rules, ui.active_tab)
                .into_iter()
                .find(|(_, r)| inside(*r));
            if let Some((item, _)) = hit {
                let pend: Vec<u32> = last_obs.as_ref().map(|o| o.pending_placement.clone()).unwrap_or_default();
            let view = View { entities: last_obs.as_ref().map(|o| o.entities.as_slice()).unwrap_or(&[]), map: &map, ore: &ore_now, pending: &pend, rules: &rules, screen };
                for cmd in ui.cancel_item(&view, item) {
                    if let Some(a) = sfx.as_ref() {
                        a.sfx(&a.click);
                    }
                    let _ = net.cmd_tx.send(cmd);
                }
                sidebar_consumed = true;
            }
        }

        // 2. 输入 → 抽象事件（每帧无条件推 Ev::Move，含无按键悬停——放置预览逐帧
        //    跟随指针；--demo 时输入全为合成、真实设备事件不进状态机）。
        let mut evs = if cfg.demo { Vec::new() } else { collect_events() };
        let mut fired: Vec<usize> = Vec::new();
        while cfg.demo && demo_next < DEMO_TIMELINE.len() {
            let el = demo_start.elapsed().as_millis() as u64;
            let (at, _step) = DEMO_TIMELINE[demo_next];
            if el < at {
                break;
            }
            evs.extend(demo_fire(demo_next, &cfg, &map, &rules, &ui, last_obs.as_ref(), screen));
            fired.push(demo_next);
            demo_next += 1;
        }
        let pend: Vec<u32> = last_obs.as_ref().map(|o| o.pending_placement.clone()).unwrap_or_default();
        let view = View {
            entities: last_obs.as_ref().map(|o| o.entities.as_slice()).unwrap_or(&[]),
            map: &map,
            ore: &ore_now,
            pending: &pend,
            rules: &rules,
            screen,
        };
        // demo 合成：真实流程要等生产完工（pending），这里在放置相关步骤保持预览，
        // 仅为「预览/非法拒绝/合法放置」画面与截图；不影响正式流程。
        if cfg.demo && (8..=12).contains(&demo_next) && !fired.contains(&7) && ui.placing.is_none() {
            if let Some((item, _)) = rules
                .items
                .iter()
                .find(|(_, d)| d.category == engine::ruleset::ItemCategory::Building)
            {
                ui.placing = Some(*item);
            }
        }

        for ev in evs {
            // 设置面板打开时：Esc 只关面板（不退放置/不投降）。
            if ui.settings_open && matches!(ev, Ev::Esc) {
                ui.settings_open = false;
                ui.quit_armed = false;
                continue;
            }
            // 侧栏/设置那次点击已被消费 → 不再落到世界（避免"点图标顺手给单位下移动令"）。
            if (sidebar_consumed || settings_consumed)
                && matches!(ev, Ev::Down { .. } | Ev::Up { .. })
            {
                continue;
            }
            for cmd in ui.on_event(ev, &view) {
                trace(&format!(
                    "→ 指令 seq {} tick {} {:?} ({})",
                    cmd.seq,
                    cmd.tick,
                    cmd.kind,
                    if cfg.spectator { "旁观不应出现！" } else { "ok" }
                ));
                if let Some(a) = sfx.as_ref() {
                    a.sfx(&a.click);
                }
                if net.cmd_tx.send(cmd).is_err() {
                    trace("指令通道已关闭（宿主收尾）");
                }
            }
        }

        // 右键抬起事件丢失（在窗口外松开 / 失焦）→ 兜底清拖拽状态，
        // 否则拖拽态会卡住，之后鼠标一动地图就跟着跑。
        if !is_mouse_button_down(MouseButton::Right) {
            ui.abort_right_drag();
        }

        // 2.4 EVA 播报：新建筑/新单位出现即播；终局播胜负
        if let (Some(a), Some(obs)) = (sfx.as_ref(), last_obs.as_ref()) {
            for e in &obs.entities {
                if !seen.insert(e.id) {
                    continue;
                }
                if e.owner != ui.slot {
                    continue;
                }
                let Some(def) = rules.items.get(&e.kind) else { continue };
                if def.is_conyard {
                    a.eva(&a.conyard_ready);
                } else if def.category == engine::ruleset::ItemCategory::Building {
                    a.eva(&a.building_complete);
                } else {
                    a.eva(&a.unit_ready);
                }
            }
            // 敌军来袭：只有敌方**作战单位**（带武器）进入己方实体 8 格内才报。
            // 之前是「任何新敌方单位出现就报」——AI 一造兵就不停播，与实际交战无关。
            if !ui.spectator {
                let mine: Vec<(f32, f32)> = obs
                    .entities
                    .iter()
                    .filter(|e| e.owner == ui.slot)
                    .map(|e| {
                        (
                            e.pos_x as f32 / COORD_SCALE as f32,
                            e.pos_y as f32 / COORD_SCALE as f32,
                        )
                    })
                    .collect();
                let mut threats: std::collections::BTreeSet<u64> = Default::default();
                if !mine.is_empty() {
                    for e in obs.entities.iter().filter(|e| e.owner != ui.slot) {
                        let armed = rules
                            .items
                            .get(&e.kind)
                            .map(|d| d.weapon.is_some())
                            .unwrap_or(false);
                        if !armed {
                            continue;
                        }
                        let (ex, ey) = (
                            e.pos_x as f32 / COORD_SCALE as f32,
                            e.pos_y as f32 / COORD_SCALE as f32,
                        );
                        if mine
                            .iter()
                            .any(|(mx, my)| (ex - mx).hypot(ey - my) <= THREAT_RADIUS)
                        {
                            threats.insert(e.id);
                        }
                    }
                }
                // 只在「有新的敌人进入威胁圈」时播；持续贴近不重复刷屏。
                let fresh = threats.difference(&threat_ids).next().is_some();
                if fresh && last_incoming_sfx.elapsed().as_secs_f32() > 8.0 {
                    last_incoming_sfx = Instant::now();
                    trace(&format!("EVA 敌军来袭（威胁 {} 个）", threats.len()));
                    a.eva(&a.enemy_incoming);
                }
                threat_ids = threats;
            }
            if !announced_end {
                if let Some(end) = net.end.lock().expect("end").as_ref() {
                    use engine::{Outcome, Verdict};
                    match end.detail.get(&ui.slot).map(|r| r.verdict) {
                        Some(Verdict::Win) => a.eva(&a.victory),
                        Some(Verdict::Lose) => a.eva(&a.defeat),
                        _ => {
                            if matches!(end.outcome, Outcome::Winner(_)) && ui.spectator {
                                a.eva(&a.victory);
                            }
                        }
                    }
                    announced_end = true;
                }
            }
        }

        // 2.45 战斗/经济音效：受击、死亡、断电
        if let (Some(a), Some(obs)) = (sfx.as_ref(), last_obs.as_ref()) {
            let mut cur: std::collections::BTreeMap<u64, (u8, i64, bool)> = Default::default();
            for e in &obs.entities {
                let is_cy = rules
                    .items
                    .get(&e.kind)
                    .map(|d| d.is_conyard)
                    .unwrap_or(false);
                cur.insert(e.id, (e.owner, e.hp, is_cy));
            }
            for (id, (owner, hp, _is_cy)) in cur.iter() {
                if let Some((_p_owner, p_hp, _)) = prev.get(id) {
                    if hp < p_hp {
                        // 任意掉血 = 有交火：枪声（高频节流）
                        if last_shot_sfx.elapsed().as_secs_f32() > 0.12 {
                            a.sfx(&a.shot);
                            last_shot_sfx = Instant::now();
                        }
                        // 己方建筑挨打 → EVA（低频节流）
                        if *owner == ui.slot && last_damage_sfx.elapsed().as_secs_f32() > 1.2 {
                            a.eva(&a.base_attacked);
                            last_damage_sfx = Instant::now();
                        }
                    }
                }
            }
            // 资金上涨 = 矿车卸货 → 采矿音（节流 2.5s）
            if !ui.spectator {
                let f = obs.economy.funds;
                if let Some(p) = prev_funds {
                    if f > p && last_harvest_sfx.elapsed().as_secs_f32() > 2.5 {
                        a.sfx(&a.harvest);
                        last_harvest_sfx = Instant::now();
                    }
                }
                prev_funds = Some(f);
            }
            // 生产队列推进 = 建造音（节流 2s）
            if obs.production.iter().any(|q| q.progress > 0)
                && last_build_sfx.elapsed().as_secs_f32() > 2.0
            {
                a.build(&a.build);
                last_build_sfx = Instant::now();
            }
            // 消失的实体 → 爆炸；敌方建造厂消失 → 专门播报
            for (id, (owner, _, is_cy)) in prev.iter() {
                if !cur.contains_key(id) {
                    a.sfx(&a.boom);
                    if *owner != ui.slot && *is_cy {
                        a.eva(&a.enemy_conyard_down);
                    }
                }
            }
            // 资金见底提示（限流 8s）
            if !ui.spectator && obs.economy.funds < 600 && last_nofunds_sfx.elapsed().as_secs_f32() > 8.0 {
                last_nofunds_sfx = Instant::now();
                a.eva(&a.no_funds);
            }
            // 断电（供需翻转）只播一次
            let (sup, dem) = (obs.economy.power_supply, obs.economy.power_demand);
            if !ui.spectator {
                if dem > sup && !low_power_announced {
                    a.eva(&a.low_power);
                    low_power_announced = true;
                } else if dem <= sup {
                    low_power_announced = false;
                }
            }
            prev = cur;
        }

        // 2.5 朝向跟踪（渲染用：从相邻帧位移推导 8 方向）
        if let Some(obs) = last_obs.as_ref() {
            for e in &obs.entities {
                facings.observe(e.id, e.pos_x, e.pos_y);
                turrets.observe(e.id, e.turret);
            }
        }

        // 3. 相机平移：方向键 + **屏幕边缘滚屏**（RA2 手感；旁观也允许）。
        //    帧率无关（按 60fps 归一）；`pan_screen(+)` = 相机朝该方向移动。
        let frame = (get_frame_time() * 60.0).clamp(0.0, 3.0);
        let speed = 0.45 * 24.0 / ui.camera.zoom.max(1.0) * 24.0 * frame;
        let key_dx =
            (is_key_down(KeyCode::Right) as i32 - is_key_down(KeyCode::Left) as i32) as f32;
        let key_dy =
            (is_key_down(KeyCode::Down) as i32 - is_key_down(KeyCode::Up) as i32) as f32;
        // 设置面板打开时不滚屏（避免在弹窗上误触）；侧栏右缘那条窄边仍可滚。
        let (edge_dx, edge_dy) = if ui.settings_open || cfg.demo || !pointer_in_window() {
            (0.0, 0.0)
        } else {
            let (mx, my) = mouse_position();
            input::edge_scroll(mx, my, screen)
        };
        let (pan_x, pan_y) = (key_dx + edge_dx, key_dy + edge_dy);
        if pan_x != 0.0 || pan_y != 0.0 {
            // 边缘滚屏比键盘稍快一点（RA2 的贴边手感）
            let k = if edge_dx != 0.0 || edge_dy != 0.0 { 1.35 } else { 1.0 };
            ui.camera.pan_screen(pan_x * speed * k, pan_y * speed * k);
        }
        ui.camera.clamp_to_map(map.w, map.h, screen);

        // 3.5 实体显示坐标平滑：朝权威位置逐帧逼近（消除 20Hz 采样的格子跳动）。
        if let Some(obs) = last_obs.as_ref() {
            let k = (get_frame_time() * 18.0).clamp(0.0, 1.0);
            disp.retain(|id, _| obs.entities.iter().any(|e| e.id == *id));
            for e in &obs.entities {
                let tx = e.pos_x as f32 / COORD_SCALE as f32;
                let ty = e.pos_y as f32 / COORD_SCALE as f32;
                match disp.get_mut(&e.id) {
                    Some(p) => {
                        p.0 += (tx - p.0) * k;
                        p.1 += (ty - p.1) * k;
                    }
                    None => {
                        disp.insert(e.id, (tx, ty));
                    }
                }
            }
        }

        // 4. 绘制（`--shot-dir` 时关键画面先渲到 RT 存 BMP，再照常上屏）。
        let end_guard = net.end.lock().expect("end 锁");
        let scene = Scene {
            obs: last_obs.as_ref(),
            map: &map,
            ore: &ore_now,
            disp: &disp,
            rules: &rules,
            ui: &ui,
            facings: &facings,
            turrets: &turrets,
            sprites: sprites.as_ref(),
            lang,
            font: cjk_font.as_ref(),
            end: end_guard.as_ref(),
            teams: &cfg.teams,
            closed: net.closed.load(Ordering::SeqCst),
        };
        if let Some(dir) = &cfg.shot_dir {
            for s in &fired {
                if let Some((_, name)) = SHOT_STEPS.iter().find(|(i, _)| i == s) {
                    render_shot(dir, name, &scene, lang, cjk_font.as_ref());
                }
            }
            if !shot_banner_done && scene.end.is_some() {
                render_shot(dir, "shot_banner", &scene, lang, cjk_font.as_ref());
                shot_banner_done = true;
            }
        }
        render::draw(&scene);
        ui::draw_sidebar(
            scene.obs,
            scene.rules,
            scene.map,
            scene.ore,
            &scene.ui.camera,
            ui.slot,
            ui.spectator,
            cfg.economy_seat,
            ui.active_tab,
            &last_obs.as_ref().map(|o| o.pending_placement.clone()).unwrap_or_default(),
            lang,
            cjk_font.as_ref(),
            sprites.as_ref(),
        );
        ui::draw_selection_panel(
            scene.obs,
            scene.rules,
            &ui.selection,
            lang,
            cjk_font.as_ref(),
            sprites.as_ref(),
        );
        if cfg.llm.is_some() {
            let lines = net.ai_lines.lock().expect("ai lines");
            let dead = net.ai_dead.lock().expect("ai dead");
            let status = net.ai_status.lock().expect("ai status").clone();
            // 注意：`end_guard` 已在上面持锁到本帧结束，这里**不能**再锁一次
            // （std::sync::Mutex 不可重入 → 会当场死锁，表现为窗口卡在启动画面）。
            let finished = end_guard.is_some();
            let (px, py, pw, ph) = ui::ai_panel_rect(screen_height());
            let (mxp, myp) = mouse_position();
            let hover = mxp >= px && mxp <= px + pw && myp >= py && myp <= py + ph;
            let status_rows = ui::ai_panel_status_rows(status.as_deref());
            let visible = ui::ai_panel_visible_rows(screen_height(), status_rows);
            let total = ui::ai_panel_row_count(&lines);
            if hover {
                // macroquad 0.4 的 mouse_wheel 返回 (x, y)；只用纵向。
                let (_, wheel_y) = mouse_wheel();
                if wheel_y != 0.0 {
                    ai_view_end =
                        ui::ai_view_end(ai_view_end, wheel_y, total, visible);
                }
            }
            if is_key_pressed(KeyCode::PageUp) {
                ai_view_end = ui::ai_view_page(ai_view_end, 1, total, visible);
            }
            if is_key_pressed(KeyCode::PageDown) {
                ai_view_end = ui::ai_view_page(ai_view_end, -1, total, visible);
            }
            ai_view_end = ui::draw_ai_panel(
                ui::ai_panel_state(&lines, ui::panel_dead(dead.as_deref(), finished), true),
                status.as_deref(),
                ai_view_end,
                lang,
                cjk_font.as_ref(),
            );
        }
        ui::draw_message_bar(&ui.status, lang, cjk_font.as_ref());
        ui::draw_settings_button(ui.settings_open, lang, cjk_font.as_ref());
        ui::draw_settings_panel(&ui, lang, cjk_font.as_ref());
        if let Some(result) = ui.defeated {
            render::draw_defeat_overlay(result);
        }
        // 用「画这一帧时」的状态再判一次：本帧刚按 Esc 开面板也能立刻还回系统光标
        if !ui.settings_open && pointer_in_window() {
            ui::draw_custom_cursor(scene.obs, scene.rules, scene.ui);
        }
        if cfg.demo && demo_next >= DEMO_TIMELINE.len() {
            let (last_at, _) = DEMO_TIMELINE[DEMO_TIMELINE.len() - 1];
            // 终局横幅留 2.5s 可见窗口（截图 + 人读）。
            if demo_start.elapsed().as_millis() as u64 > last_at + 2500 {
                trace("demo 冒烟脚本走完，自动退出");
                std::process::exit(0);
            }
        }
        next_frame().await;
    }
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
    if let Some(ch) = get_char_pressed() {
        if let Some(n) = ch.to_digit(10) {
            if (1..=9).contains(&n) {
                evs.push(if ctrl { Ev::CtrlNum(n as u8) } else { Ev::Num(n as u8) });
            }
        }
    }
    evs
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
            for seat in 0..8u8 {
                sp.draw(m.key, seat, 0, 0, 0, x, y, kb);
                x += m.cell.0 * kb + 6.0;
            }
            y += m.cell.1 * kb + 8.0;
        }
        // 下半区：单位 —— 每个条目一行，8 个朝向（k=1，看投影与朝向）
        y += 16.0;
        for m in sprites::Sprites::all_meta().iter().filter(|m| m.dirs > 1) {
            let mut x = 24.0;
            for d in 0..8u8 {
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
    ui::draw_custom_cursor(scene.obs, scene.rules, scene.ui);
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
                        .map(|d| d.category == engine::ruleset::ItemCategory::Building)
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

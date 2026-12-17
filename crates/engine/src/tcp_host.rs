//! TCP 宿主（进程外 Bot 对战的宿主侧）：NDJSON 线格式 + 握手逐字段校验 +
//! 席位会话挂载 + 逐 tick 推帧/收令——**真实第三方进程**（任意语言，
//! 如 `bots/examples/python_miner`）与官方 Bot（`bots/official`）对战的手动
//! 验收路径（设计成功标准 3）。
//!
//! # 语义契约
//!
//! - **宿主侧 NDJSON 成帧**：每条消息一行 JSON 对象（UTF-8）；对端连上后**先发**
//!   自己的 [`Handshake`] 一行（席位 = 对端声明），宿主收下后先查**席位边界**
//!   （参赛 `slot < seats`；旁观 `slot >= seats`，独立编号不与参赛席位重叠）
//!   + [`protocol::verify_handshake`] 同口径校验元数据九字段（角色 `Player` /
//!   `Spectator`；席位越界/撞号/元数据不符**中止**——拒连，不入挂载），再回一行
//!   己方握手（同席位/同角色）供对端校验。与 bot 侧 `bot_sdk::connect`
//!   （先发后收）与「先发后收」的第三方实现（如 Python 示例）同构。
//! - **旁观席位**：`Role::Spectator` 不计入 `seats`、全部帧走上帝全图分支
//!   （[`Engine::observation`] + [`Role::Spectator`]），永不 submit（若发指令，
//!   [`crate::intake::SubmitError::WrongRole`] 兜底踢掉）。对局开始后仍可通过
//!   后台 accept 线程接入旁观者（参赛席位在对局开始后一律拒连）。
//! - **连接期限**：等待 `seats` 个参赛席位连上有总期限 [`ACCEPT_TIMEOUT`]，
//!   超时返回明确 [`HostError::Wire`]（列出未连上的席位），宿主与
//!   `scripts/run_bot_match.sh` 不会无限双挂。
//! - **每 tick 顺序**（[`crate::host::run_headless`] 同源）：注入逻辑时钟
//!   （`t * tick_len`，引擎绝不读墙钟）→ 每席位独立通道按席位号升序各取至多
//!   [`PER_SEAT_DRAIN_PER_TICK`] 条收令 [`crate::engine::Engine::submit`] 入队
//!   （N = 1，下一 `step()` 生效；丢弃类 TooLate/OverCap/DuplicateSeq 不中止——
//!   引擎已记空操作）→ realtime 且有真人席位时开 10ms 宽限窗口只读真人通道 →
//!   `step()` → 逐席位推帧（[`Engine::observation`] 过滤管线 →
//!   [`Engine::push_observation`]，满则淘汰最旧帧）→ 日志落盘。
//!   开局先推 **tick-0 首帧**（与 [`crate::host::run_headless`] 对齐）。
//! - **越权 = 协议违规**：`WrongRole` 由宿主处置——**踢掉该席位**
//!   （[`Engine::mark_disconnected`]，终局按 `disconnect` 裁决），世界照常推进。
//! - **死亡信号只有三种（沉默 ≠ 断开）**：**EOF/RST**、**读错误**、**写失败
//!   （含 [`WRITE_TIMEOUT`] 写超时）**。指令行**不设读超时**——人类观战 30 秒
//!   不动、官方/Python Bot 无事可做长时间不发指令都是合法沉默，**绝不当断开**。
//!   读端离场先登记 `closed` 兜底集合（通道满也不丢），写失败登记 `write_failed`，
//!   主循环每 tick 消费两者并 `kick_seat`（幂等）。
//! - **不可信对端加固（最小面）**：握手总时长上限 [`HANDSHAKE_TOTAL_TIMEOUT`]
//!   （单次读 [`HANDSHAKE_READ_TIMEOUT`]）、单行长度上限 [`MAX_LINE_BYTES`]
//!   （防无界 `read_line` 内存攻击）；任一违规 = 拒连/断开该席位（不中止宿主）。
//!   重复 slot 声明**拒该连接并继续等待**。每个席位独立有界指令通道
//!   （[`SEAT_CMD_CHANNEL_CAP`]），读线程满则**阻塞发送**形成自身背压，不丢指令
//!   也不挤占其他席位。
//! - **席位离场**：socket EOF / 读错误 / 写失败 → [`Engine::mark_disconnected`]——
//!   Bot 崩溃/断开**不拖死引擎**（已知债务红线），终局按 `disconnect` 裁决。
//! - **推帧 = 宿主侧有界发送缓冲**：帧入席位 [`crate::session::ObsQueue`]（容量
//!   [`crate::session::OBS_QUEUE_CAP`]，满则**淘汰最旧帧**），每席位一个**发送线程**
//!   出队写 socket（慢消费者丢旧帧、tick 不等——设计「帧可丢、tick 不能等」）。
//!   终局时**强制推送终局帧**（[`Engine::push_final_observation`]：淘汰最旧帧）。
//! - **关闭序（半开对端不挂死宿主）**：推终局帧 → 限时回收旁观 accept 线程 →
//!   对已 `kicked`/`closed`/写失败席位 `shutdown` → 等待发送线程直到总期限
//!   [`DRAIN_DEADLINE`]，到期强制 `shutdown` 剩余 socket 再 join → drop 命令
//!   接收端并 join 读线程 → 关监听（函数返回）。
//!   **对端冻结/不读不会挂死宿主**，终局帧对正常对端仍是尽力投递。
//! - **节拍与权限**：`realtime` = 按墙钟 `tick_hz` 推进（逻辑时钟仍是
//!   `t * tick_len`），并仅在存在真人席位时开 [`crate::session::HUMAN_PLAYER_GRACE_MS`]
//!   读取宽限窗口；缺省快跑不限速（验收/CI 用）且不开宽限。`SetSpeed` 只对
//!   **真人席位**生效（Bot 仍照常 submit 进日志，但忽略调速并首次告警）。
//!   终局（[`Engine::end_state`]）即提前收束。
//! - 无真实 socket 的单测/集成测试仍走 [`crate::host::run_headless`] /
//!   `bot_sdk::connect_memory`（规约硬规则：集成测试不起真实 TCP）——本模块的
//!   验证 = 手动验收（真实进程对局）。

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use protocol::{
    verify_handshake, CommandKind, Handshake, PlayerCommand, PlayerId, Role, COORD_SCALE, HP_SCALE,
    MONEY_SCALE,
};

use crate::engine::{Engine, EngineConfig};
use crate::host::{game_meta, HostError, RunSummary, ENGINE_VERSION};
use crate::intake::SubmitError;
use crate::log::CommandLog;
use crate::ruleset::Ruleset;
use crate::session::Session;
use crate::teams::TeamAssignment;

/// 握手行单次读超时（未认证对端不可信；超时即拒连，不拖住 accept 循环）。
pub const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// 握手总时长上限：慢速逐字节发送不得突破单次读超时（防 B8 慢速攻击）。
pub const HANDSHAKE_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
/// 等待参赛席位全部连上的总期限：超时返回明确 [`HostError::Wire`]（列出未连上
/// 的席位），宿主与 `scripts/run_bot_match.sh` 不会无限双挂。
pub const ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
/// 写超时（握手回执 + 全部观察帧）：对端不读则 `writeln!/flush` 最多阻塞本值
/// 即报错——发送线程**丢弃该帧、标记该席位写失败并返回**，绝不重试阻塞；
/// 宿主 join 发送线程因此不会因冻结对端而永久挂死。
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// 收尾排空总期限：到期末完成的发送线程强制 shutdown 连接后回收。
pub const DRAIN_DEADLINE: Duration = Duration::from_secs(3);
/// 单行长度上限（握手/指令 NDJSON 行）：防无界 `read_line` 内存攻击。
/// 64 KiB 对合法消息（实体观察行最长，实体会被过滤到可见集）远够。
pub const MAX_LINE_BYTES: usize = 64 * 1024;
/// 每席位独立指令通道容量：读线程在满通道上**阻塞发送**（自己的 TCP 接收
/// 缓冲被填满形成背压），不丢指令也不影响其他席位。
pub const SEAT_CMD_CHANNEL_CAP: usize = 4096;
/// 主循环每 tick 从每个席位通道最多取出的指令数（等于 `intake` 硬护栏 2048），
/// 剩余留到下一 tick，防止刷屏 Bot 拖死 tick 推进。
pub const PER_SEAT_DRAIN_PER_TICK: usize = 2048;

/// 宿主超时配置（生产用常量默认值；测试注入更短超时，避免等待真实时间）。
#[derive(Clone, Copy, Debug)]
struct HostTimeouts {
    accept: Duration,
    drain: Duration,
    handshake_total: Duration,
}

impl Default for HostTimeouts {
    fn default() -> Self {
        HostTimeouts {
            accept: ACCEPT_TIMEOUT,
            drain: DRAIN_DEADLINE,
            handshake_total: HANDSHAKE_TOTAL_TIMEOUT,
        }
    }
}

/// 握手完成、待主循环挂载的旁观连接（后台 accept 线程 → 主循环）。
struct Prepared {
    session: Session,
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

/// 一个 TCP 席位的宿主侧句柄（保活 socket 用于收尾 shutdown）。
struct Seat {
    session: Session,
    stream: TcpStream,
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
}

/// 收尾时需要先 `shutdown` 的席位：已踢（越权/离场/写失败）∪ 已登记写失败，
/// `PlayerId` 升序。纯函数便于单测（不依赖真实 socket）。
fn seats_to_shutdown(
    kicked: &BTreeSet<PlayerId>,
    write_failed: &BTreeSet<PlayerId>,
) -> Vec<PlayerId> {
    kicked.union(write_failed).copied().collect()
}

/// 踢掉席位（幂等）：首次踢时登记离场败因（终局按 `disconnect` 裁决）。
fn kick_seat(engine: &mut Engine, kicked: &mut BTreeSet<PlayerId>, slot: PlayerId) -> bool {
    if kicked.insert(slot) {
        engine.mark_disconnected(slot);
        true
    } else {
        false
    }
}

/// 消费读端兜底集合：返回尚未被踢的席位（升序），已踢席位不重复返回。
fn take_new_closed(
    closed: &Mutex<BTreeSet<PlayerId>>,
    kicked: &BTreeSet<PlayerId>,
) -> Vec<PlayerId> {
    closed
        .lock()
        .expect("closed 锁中毒（持有者 panic），按 bug 处理")
        .iter()
        .copied()
        .filter(|slot| !kicked.contains(slot))
        .collect()
}

/// 操作是否应改宿主 pacing：仅真人席位 + 提交成功 + `SetSpeed`，clamp 250–5000。
fn speed_change(
    session: &Session,
    cmd: &PlayerCommand,
    submitted: &Result<(), SubmitError>,
) -> Option<f64> {
    if !session.is_human || submitted.is_err() {
        return None;
    }
    match &cmd.kind {
        CommandKind::SetSpeed { permille } => Some(((*permille).clamp(250, 5_000) as f64) / 1000.0),
        _ => None,
    }
}

/// 每 tick 从多个席位通道取指令：按席位号升序、席位内到达序、每席位至多
/// `cap` 条；`only` 非空时只取指定席位（宽限窗口只读真人席位）。
fn drain_seats(
    rxs: &[(PlayerId, Receiver<PlayerCommand>)],
    only: &[PlayerId],
    cap: usize,
) -> Vec<(PlayerId, PlayerCommand)> {
    let mut order: Vec<usize> = (0..rxs.len()).collect();
    order.sort_by_key(|&i| rxs[i].0);
    let mut out = Vec::new();
    for i in order {
        let (slot, rx) = &rxs[i];
        if !only.is_empty() && !only.contains(slot) {
            continue;
        }
        for _ in 0..cap {
            match rx.try_recv() {
                Ok(cmd) => out.push((*slot, cmd)),
                Err(_) => break,
            }
        }
    }
    out
}

/// 从全部席位通道取指令（每席位至多 `cap` 条）。
fn drain_seat_commands(
    rxs: &[(PlayerId, Receiver<PlayerCommand>)],
    cap: usize,
) -> Vec<(PlayerId, PlayerCommand)> {
    drain_seats(rxs, &[], cap)
}

/// 宽限窗口适用的席位：真人参赛席位（升序）。
fn grace_window_seats(seats: &[Session]) -> Vec<PlayerId> {
    let mut out: Vec<PlayerId> = seats
        .iter()
        .filter(|s| s.is_human)
        .map(|s| s.slot)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// realtime 且有真人席位时才开宽限窗口（`--fast` 不开）。
fn grace_ms_for(realtime: bool, seats: &[Session]) -> u64 {
    if realtime && !grace_window_seats(seats).is_empty() {
        crate::session::HUMAN_PLAYER_GRACE_MS
    } else {
        0
    }
}

/// 轮询 writer 结束直到截止，返回仍未结束的句柄数。
fn wait_writers(handles: &[&JoinHandle<()>], deadline: Instant) -> usize {
    loop {
        let pending = handles.iter().filter(|h| !h.is_finished()).count();
        if pending == 0 || Instant::now() >= deadline {
            return pending;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        thread::sleep(left.min(Duration::from_millis(20)));
    }
}

/// 限时 join：每 20ms 检查 `is_finished`，超时返回 false（线程 detach 语义，
/// 进程退出时回收），不阻塞宿主收尾。
fn join_with_timeout(handle: JoinHandle<()>, timeout: Duration) -> bool {
    let start = Instant::now();
    while !handle.is_finished() {
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = handle.join();
    true
}

/// `--ticks` 预分配上限：不超过软超时 tick 数 + 1，也不超过 1M（防极大值 panic）。
fn reserve_len(ticks: u64, soft_timeout: u64) -> usize {
    ticks.min(soft_timeout.saturating_add(1)).min(1 << 20) as usize
}

/// 逐席位推普通观察帧（跳过已踢席位——**不再向死队列 push**）。
fn push_frames<'a>(
    engine: &Engine,
    sessions: impl IntoIterator<Item = &'a Session>,
    kicked: &BTreeSet<PlayerId>,
) {
    for session in sessions {
        if kicked.contains(&session.slot) {
            continue;
        }
        let obs = engine.observation(session.slot, session.role.clone());
        engine.push_observation(&session.obs_queue, obs);
    }
}

/// 逐席位推**终局帧**（强制入队、不被背压丢弃；跳过已踢席位）。
fn push_final_frames<'a>(
    engine: &Engine,
    sessions: impl IntoIterator<Item = &'a Session>,
    kicked: &BTreeSet<PlayerId>,
) {
    for session in sessions {
        if kicked.contains(&session.slot) {
            continue;
        }
        let obs = engine.observation(session.slot, session.role.clone());
        engine.push_final_observation(&session.obs_queue, obs);
    }
}

/// 提交本 tick 取到的指令并应用宿主侧副作用（WrongRole 踢席位、SetSpeed 调速）。
fn apply_commands(
    engine: &mut Engine,
    seats: &[Seat],
    kicked: &mut BTreeSet<PlayerId>,
    speed_now: &mut f64,
    bot_speed_warned: &mut bool,
    cmds: Vec<(PlayerId, PlayerCommand)>,
) {
    for (slot, cmd) in cmds {
        if kicked.contains(&slot) {
            continue;
        }
        let Some(seat) = seats.iter().find(|s| s.session.slot == slot) else {
            continue;
        };
        let speed_cmd = match &cmd.kind {
            CommandKind::SetSpeed { .. } => Some(cmd.clone()),
            _ => None,
        };
        let submitted = engine.submit(&seat.session, cmd);
        if let Some(scmd) = speed_cmd {
            if let Some(new_speed) = speed_change(&seat.session, &scmd, &submitted) {
                *speed_now = new_speed;
                println!("[host] 席位 {slot} 设置游戏速度 {speed_now:.2}×");
            } else if !seat.session.is_human && !*bot_speed_warned {
                println!("[host] 席位 {slot}（Bot）的 SetSpeed 被忽略");
                *bot_speed_warned = true;
            }
        }
        match submitted {
            Ok(())
            | Err(SubmitError::TooLate | SubmitError::OverCap | SubmitError::DuplicateSeq) => {}
            // 越权 = 协议违规（含旁观发指令）：踢席位。
            Err(SubmitError::WrongRole) => {
                if kick_seat(engine, kicked, slot) {
                    println!("[host] 席位 {slot} 越权提交，断开该席位");
                    let _ = seat.stream.shutdown(Shutdown::Both);
                }
            }
        }
    }
}

/// 一次指令行读取的结果（**沉默/暂时不可读 ≠ 断开**）。
#[derive(Debug, PartialEq)]
enum ReadAction {
    Cmd(PlayerCommand),
    Closed,
}

/// 读一条指令（NDJSON 单行）：EOF / 线格式违规 / 读错误 → [`ReadAction::Closed`]；
/// `WouldBlock`/`TimedOut`/`Interrupted` 等暂时态 → **继续循环**（沉默存活）。
fn read_command<R: BufRead>(reader: &mut R) -> ReadAction {
    loop {
        // 指令阶段无总时长限制（沉默合法）；仅靠读取窗口与 shutdown 控制生命周期。
        let deadline = Instant::now() + Duration::from_secs(365 * 24 * 3600);
        let mut noop = |_left: Duration| -> io::Result<()> { Ok(()) };
        match read_line_limited(reader, MAX_LINE_BYTES, deadline, &mut noop) {
            Ok(Some(line)) => {
                return match serde_json::from_str(line.trim_end_matches(['\n', '\r'])) {
                    Ok(cmd) => ReadAction::Cmd(cmd),
                    Err(_) => ReadAction::Closed, // 线格式违规 = 不可信对端
                };
            }
            // EOF：对端关闭。
            Ok(None) => return ReadAction::Closed,
            // 暂时不可读（防御性：指令行本不设读超时）→ 继续等，不判死亡。
            Err(e) if is_transient_read_error(e.kind()) => continue,
            // 读错误 / 行超长 / 非 UTF-8：断开该席位。
            Err(_) => return ReadAction::Closed,
        }
    }
}

/// 暂时态读错误（不是死亡信号）。
fn is_transient_read_error(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// TCP 宿主运行一局：`seats` 个参赛席位（**席位号 = 对端握手声明**，撞号/越界拒连）
/// 全部连上且握手通过后开局；另接受任意数量的**旁观席位**（`slot >= seats`，
/// 不计入 `seats`、只读、上帝全图）。逐 tick 推进至终局或 `ticks` 上限（**上限**：
/// 终局提前收束时实际更少）；日志写 `log_path`（[`game_meta`] 真哈希口径）。
///
/// `realtime` = 按墙钟节拍（逻辑时钟不受影响）；缺省快跑。
#[allow(clippy::too_many_arguments)]
pub fn run_tcp_host(
    cfg: EngineConfig,
    seed: u64,
    ticks: u64,
    log_path: &Path,
    listen: &str,
    seats: u8,
    realtime: bool,
    // 实时节拍倍速（realtime 生效；1.0 = 按 tick_hz，>1 更快）
    speed: f32,
    map: crate::map::MapData,
    rules: Ruleset,
    teams: TeamAssignment,
) -> Result<RunSummary, HostError> {
    run_tcp_host_with_human_slots(
        cfg, seed, ticks, log_path, listen, seats, realtime, speed, map, rules, teams, &[],
    )
}

/// 同 [`run_tcp_host`]，但显式指定哪些参赛席位是真人（用于 SetSpeed 权限与迟到宽限窗口）。
/// 宿主命令行 `--human-slot` 由客户端启动器传入；未指定的席位按 Bot 处理。
#[allow(clippy::too_many_arguments)]
pub fn run_tcp_host_with_human_slots(
    cfg: EngineConfig,
    seed: u64,
    ticks: u64,
    log_path: &Path,
    listen: &str,
    seats: u8,
    realtime: bool,
    speed: f32,
    map: crate::map::MapData,
    rules: Ruleset,
    teams: TeamAssignment,
    human_slots: &[PlayerId],
) -> Result<RunSummary, HostError> {
    let listener = TcpListener::bind(listen).map_err(HostError::Io)?;
    run_tcp_host_on(
        listener,
        cfg,
        seed,
        ticks,
        Some(log_path),
        seats,
        realtime,
        speed,
        map,
        rules,
        teams,
        HostTimeouts::default(),
        human_slots,
        None,
    )
}

/// 宿主录制/停止选项：`log_path = None` 表示不录制；`stop_on_seat_leave`
/// 让指定席位被淘汰/离场后立即停止推进（多席位 FFA/1v4 的退出收尾）。
#[derive(Clone, Copy, Debug, Default)]
pub struct HostOptions<'a> {
    pub log_path: Option<&'a Path>,
    pub stop_on_seat_leave: Option<PlayerId>,
}

/// 带完整选项的 TCP 宿主入口（bin 与客户端启动器使用）。
#[allow(clippy::too_many_arguments)]
pub fn run_tcp_host_with_options(
    cfg: EngineConfig,
    seed: u64,
    ticks: u64,
    listen: &str,
    seats: u8,
    realtime: bool,
    speed: f32,
    map: crate::map::MapData,
    rules: Ruleset,
    teams: TeamAssignment,
    human_slots: &[PlayerId],
    opts: HostOptions<'_>,
) -> Result<RunSummary, HostError> {
    let listener = TcpListener::bind(listen).map_err(HostError::Io)?;
    run_tcp_host_on(
        listener,
        cfg,
        seed,
        ticks,
        opts.log_path,
        seats,
        realtime,
        speed,
        map,
        rules,
        teams,
        HostTimeouts::default(),
        human_slots,
        opts.stop_on_seat_leave,
    )
}

/// 主循环停止判定：正常终局，或指定席位已出局（多席位退出/淘汰收尾）。
fn should_stop(engine: &Engine, stop_on_seat_leave: Option<PlayerId>) -> bool {
    engine.end_state().is_some()
        || stop_on_seat_leave.is_some_and(|s| engine.eliminated().contains_key(&s))
}

/// 宿主核心（内部入口，超时可注入以便单测）：从已绑定的监听器开始跑一局。
#[allow(clippy::too_many_arguments)]
fn run_tcp_host_on(
    listener: TcpListener,
    cfg: EngineConfig,
    seed: u64,
    ticks: u64,
    log_path: Option<&Path>,
    seats: u8,
    realtime: bool,
    speed: f32,
    map: crate::map::MapData,
    rules: Ruleset,
    teams: TeamAssignment,
    timeouts: HostTimeouts,
    human_slots: &[PlayerId],
    stop_on_seat_leave: Option<PlayerId>,
) -> Result<RunSummary, HostError> {
    // PF6：宿主路径不保留整局账本（只留最后一条）。
    let host_cfg = EngineConfig { keep_applied_log: false, ..cfg };
    let mut engine =
        Engine::new_with_teams(host_cfg, seed, map.clone(), rules.clone(), teams.clone())
            .map_err(HostError::Init)?;
    let meta = game_meta(seed, &cfg, &map, &rules, &teams);
    let mut log = match log_path {
        Some(p) => Some(CommandLog::create(p, &meta).map_err(HostError::Io)?),
        None => None,
    };
    let initial_ore: u64 = map.ore.iter().map(|&v| u64::from(v)).sum();

    // 非阻塞 accept：参赛席位等待有总期限，旁观者可在对局开始后继续接入。
    listener.set_nonblocking(true).map_err(HostError::Io)?;
    let (spec_tx, spec_rx) = mpsc::channel::<Prepared>();
    let shutdown = Arc::new(AtomicBool::new(false));
    // 写失败席位（发送线程写超时/错误时登记；收尾 join 前据此 shutdown）。
    let write_failed: Arc<Mutex<BTreeSet<PlayerId>>> = Arc::new(Mutex::new(BTreeSet::new()));
    // 读端离场席位（EOF/读错误/线格式违规时登记，主循环每 tick 消费兜底）。
    let closed: Arc<Mutex<BTreeSet<PlayerId>>> = Arc::new(Mutex::new(BTreeSet::new()));

    // 连接 + 握手（席位 = 对端声明；握手元数据 = 宿主权威口径）。
    // 每个新连接单独起握手线程（带总截止时间），主线程继续 accept/检查期限，
    // 一个慢连接不阻塞其他客户端、也不拖过 ACCEPT_TIMEOUT。
    let mut seat_v: Vec<Seat> = Vec::new();
    let mut seat_cmd_rxs: Vec<(PlayerId, Receiver<PlayerCommand>)> = Vec::new();
    let mut players: u8 = 0;
    let (hs_tx, hs_rx) = mpsc::channel::<Result<Prepared, (String, TcpStream)>>();
    let deadline = Instant::now() + timeouts.accept;
    while players < seats {
        if Instant::now() >= deadline {
            let missing: Vec<PlayerId> = (0..seats)
                .filter(|slot| {
                    !seat_v
                        .iter()
                        .any(|s| s.session.slot == *slot && s.session.role == Role::Player)
                })
                .collect();
            return Err(HostError::Wire(format!(
                "等待参赛席位连接超时（{}s）：未连上席位 {missing:?}",
                timeouts.accept.as_secs()
            )));
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                if let Err(e) = stream.set_nonblocking(false) {
                    println!("[host] 拒绝连接 {peer}: 设置阻塞模式失败: {e}");
                    let _ = stream.shutdown(Shutdown::Both);
                } else {
                    let tx = hs_tx.clone();
                    let map_hs = map.clone();
                    let rules_hs = rules.clone();
                    let teams_hs = teams.clone();
                    let hs_timeout = timeouts.handshake_total;
                    thread::spawn(move || {
                        let res = prepare_connection(
                            stream, seats, &map_hs, &rules_hs, &teams_hs, true, hs_timeout,
                        );
                        let _ = tx.send(res);
                    });
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(HostError::Io(e)),
        }
        // 收取已完成的握手结果（非阻塞）。
        loop {
            match hs_rx.try_recv() {
                Ok(Ok(mut prepared)) => {
                    if human_slots.contains(&prepared.session.slot)
                        && prepared.session.role == Role::Player
                    {
                        prepared.session.is_human = true;
                    }
                    let slot = prepared.session.slot;
                    let peer = prepared
                        .stream
                        .peer_addr()
                        .map(|a| a.to_string())
                        .unwrap_or_else(|_| "?".to_string());
                    if seat_v.iter().any(|s| s.session.slot == slot) {
                        println!("[host] 拒绝连接 {peer}: 席位 {slot} 重复声明（该席位已在座）");
                        let _ = prepared.stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    let is_player = prepared.session.role == Role::Player;
                    match start_seat(&mut engine, prepared, &shutdown, &write_failed, &closed) {
                        Ok((seat, cmd_rx)) => {
                            println!("[host] 席位 {slot} 已连接（{peer}）握手通过");
                            seat_cmd_rxs.push((slot, cmd_rx));
                            seat_v.push(seat);
                            if is_player {
                                players += 1;
                            }
                        }
                        Err(e) => println!("[host] 拒绝连接 {peer}: 建立发送线程失败: {e}"),
                    }
                }
                Ok(Err((msg, stream))) => {
                    let peer = stream
                        .peer_addr()
                        .map(|a| a.to_string())
                        .unwrap_or_else(|_| "?".to_string());
                    println!("[host] 拒绝连接 {peer}: {msg}");
                    let _ = stream.shutdown(Shutdown::Both);
                }
                Err(mpsc::TryRecvError::Empty) | Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        if players < seats {
            thread::sleep(Duration::from_millis(5));
        }
    }
    drop(hs_tx);
    // 开局前已接入但握手线程尚未回报的旁观者（典型：Python 旁观比 Rust Bot 慢）：
    // 转交给主循环继续挂载，不能随 hs_rx 一起丢失。
    let pending_spec_handle =
        spawn_pending_spec_forwarder(hs_rx, spec_tx.clone(), shutdown.clone());

    // 开局首帧（tick-0 状态；与 run_headless 对齐）。
    push_frames(&engine, seat_v.iter().map(|s| &s.session), &BTreeSet::new());

    // 对局开始后：后台 accept 旁观连接（参赛席位一律拒连）。
    let spec_handle = spawn_spectator_acceptor(
        listener,
        seats,
        map.clone(),
        rules.clone(),
        teams.clone(),
        spec_tx,
        shutdown.clone(),
        timeouts.handshake_total,
    );

    let tick_len_ms = 1000 / u64::from(cfg.tick_hz);
    let reserve = reserve_len(ticks, cfg.soft_timeout_ticks);
    let mut hashes = Vec::with_capacity(reserve);
    let mut step_ms: Vec<f64> = Vec::with_capacity(reserve);
    let mut kicked: BTreeSet<PlayerId> = BTreeSet::new();
    let start = Instant::now();
    // **动态倍速**（游戏速度）：初值 = `--speed`，运行期由真人 SetSpeed 改写。
    let mut speed_now: f64 = f64::from(speed.max(0.05));
    let mut bot_speed_warned = false;
    let mut next_at = start;
    let mut ran: u64 = 0;

    // 宽限窗口席位固定为赛前接入的真人参赛席位（旁观与后接入者非真人）。
    let initial_sessions: Vec<Session> = seat_v.iter().map(|s| s.session.clone()).collect();
    let grace_human_seats = grace_window_seats(&initial_sessions);
    let grace_ms = grace_ms_for(realtime, &initial_sessions);

    for t in 0..ticks {
        engine.inject_now(t * tick_len_ms);
        // 新旁观者接入（后台 accept 线程 → 主循环挂载 + 立即推当帧）。
        while let Ok(prepared) = spec_rx.try_recv() {
            let slot = prepared.session.slot;
            if prepared.session.role != Role::Spectator {
                println!("[host] 拒绝连接: 对局已开始，仅接受旁观连接（slot {slot}）");
                let _ = prepared.stream.shutdown(Shutdown::Both);
                continue;
            }
            if seat_v.iter().any(|s| s.session.slot == slot) {
                println!("[host] 拒绝旁观连接: 席位 {slot} 重复声明");
                let _ = prepared.stream.shutdown(Shutdown::Both);
                continue;
            }
            match start_seat(&mut engine, prepared, &shutdown, &write_failed, &closed) {
                Ok((seat, cmd_rx)) => {
                    // PF5：新接入旁观者首帧强制带全量矿量，无需等下一个 20 tick 周期。
                    let obs = engine.observation_full_ore(seat.session.slot, seat.session.role.clone());
                    engine.push_observation(&seat.session.obs_queue, obs);
                    println!("[host] 旁观席位 {slot} 已连接（只读上帝视角）");
                    seat_cmd_rxs.push((slot, cmd_rx));
                    seat_v.push(seat);
                }
                Err(e) => println!("[host] 拒绝旁观连接: 建立发送线程失败: {e}"),
            }
        }
        // 本 tick 全席位指令：每席位至多 PER_SEAT_DRAIN_PER_TICK 条，按席位升序。
        let cmds = drain_seat_commands(&seat_cmd_rxs, PER_SEAT_DRAIN_PER_TICK);
        apply_commands(
            &mut engine,
            &seat_v,
            &mut kicked,
            &mut speed_now,
            &mut bot_speed_warned,
            cmds,
        );
        // H7 realtime 真人宽限：开 10ms 窗口，窗口内只读真人席位（Bot 留到下一 tick）。
        if grace_ms > 0 {
            thread::sleep(Duration::from_millis(grace_ms));
            let cmds = drain_seats(&seat_cmd_rxs, &grace_human_seats, PER_SEAT_DRAIN_PER_TICK);
            apply_commands(
                &mut engine,
                &seat_v,
                &mut kicked,
                &mut speed_now,
                &mut bot_speed_warned,
                cmds,
            );
        }
        // 读端离场兜底：读线程在发离场信号前先登记 closed，通道满也不丢。
        for slot in take_new_closed(&closed, &kicked) {
            if kick_seat(&mut engine, &mut kicked, slot) {
                println!("[host] 席位 {slot} 离场（EOF/读错误）");
            }
        }
        // 写失败兜底：发送线程登记 write_failed，主循环每 tick 消费。
        let failed_now: Vec<PlayerId> = write_failed
            .lock()
            .expect("write_failed 锁中毒（持有者 panic），按 bug 处理")
            .iter()
            .copied()
            .filter(|slot| !kicked.contains(slot))
            .collect();
        for slot in failed_now {
            if kick_seat(&mut engine, &mut kicked, slot) {
                println!("[host] 席位 {slot} 写出失败/超时，断开该席位");
                if let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) {
                    let _ = seat.stream.shutdown(Shutdown::Both);
                }
            }
        }
        let tick_start = Instant::now();
        engine.step();
        // 推帧（宿主生产者口径；踢掉的席位不再收帧）。
        push_frames(&engine, seat_v.iter().map(|s| &s.session), &kicked);
        let rec = engine
            .last_tick_record()
            .expect("step() 必归档一条 TickRecord");
        if let Some(log) = log.as_mut() {
            log.append_tick(rec).map_err(HostError::Io)?;
            log.flush().map_err(HostError::Io)?;
        }
        hashes.push(engine.state_hash());
        step_ms.push(tick_start.elapsed().as_secs_f64() * 1000.0);
        ran = t + 1;

        if should_stop(&engine, stop_on_seat_leave) {
            break;
        }
        if realtime {
            // 增量排程：改倍速后**下一 tick 立即生效**（不回补历史时间）。
            let step_ms = tick_len_ms as f64 / speed_now.max(0.05);
            next_at += Duration::from_secs_f64(step_ms / 1000.0);
            let now = Instant::now();
            if next_at > now {
                thread::sleep(next_at - now);
            } else if now.duration_since(next_at) > Duration::from_millis(500) {
                // 落后超过 0.5s（宿主卡顿/倍速调低）→ 重新对齐，避免连追一串无睡眠 tick
                next_at = now;
            }
        }
        if (t + 1) % 200 == 0 {
            println!("[host] tick {}…", t + 1);
        }
    }

    // PF7：终局/收尾必 flush（即使未满 20 tick 批量窗口）。
    if let Some(log) = log.as_mut() {
        log.flush().map_err(HostError::Io)?;
    }
    // 终局帧：最后一条观察携带 `EndState`，强制入队（淘汰最旧帧，不被背压丢弃）。
    if engine.end_state().is_some() {
        push_final_frames(&engine, seat_v.iter().map(|s| &s.session), &kicked);
    }

    // 收尾（半开对端不挂死）：终局帧已强制入队 → 通知发送线程排空退出；
    // 旁观 accept 线程限时 join（慢握手中途不拖死收尾）；首次 shutdown 已踢/
    // 已离场/写失败席位；等待发送线程直到总截止 DRAIN_DEADLINE，超时对所有剩余
    // 连接强制 shutdown 后再 join；读线程在关闭 socket 与 drop 接收端后 join。
    shutdown.store(true, Ordering::SeqCst);
    let _ = join_with_timeout(spec_handle, Duration::from_secs(1));
    let _ = join_with_timeout(pending_spec_handle, Duration::from_secs(1));
    drop(spec_rx);
    // drop 各席位命令接收端：解阻塞在满通道 send 上的读线程。
    drop(seat_cmd_rxs);
    let failed: BTreeSet<PlayerId> = write_failed
        .lock()
        .expect("write_failed 锁中毒（持有者 panic），按 bug 处理")
        .clone();
    for slot in seats_to_shutdown(&kicked, &failed) {
        if let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) {
            let _ = seat.stream.shutdown(Shutdown::Both);
        }
    }
    let drain_until = Instant::now() + timeouts.drain;
    let writer_handles: Vec<&JoinHandle<()>> =
        seat_v.iter().filter_map(|s| s.writer.as_ref()).collect();
    let pending_writers = wait_writers(&writer_handles, drain_until);
    if pending_writers > 0 {
        // 到期仍未结束：强制关闭全部连接，阻塞中的 write 立即报错返回。
        for seat in &seat_v {
            let _ = seat.stream.shutdown(Shutdown::Both);
        }
    }
    for seat in &mut seat_v {
        if let Some(h) = seat.writer.take() {
            let _ = h.join();
        }
    }
    // 正常对端：发送线程已排空队列后退出；此时关剩余 socket 并解阻塞读线程。
    for mut seat in seat_v {
        let _ = seat.stream.shutdown(Shutdown::Both);
        if let Some(h) = seat.reader.take() {
            let _ = h.join();
        }
    }
    let remaining_ore: u64 = engine
        .world()
        .map
        .ore_amounts
        .values()
        .map(|&v| u64::from(v))
        .sum();
    println!("[host] 矿量: 初始 {initial_ore} 剩余 {remaining_ore}（默认不再生，成功标准 7）");
    let step = step_stats(&mut step_ms);
    Ok(RunSummary {
        ticks: ran,
        hashes,
        meta,
        end_state: engine.end_state().cloned(),
        step,
    })
}

/// 对接入连接做握手（总时长至多 `handshake_total`，单次读至多
/// [`HANDSHAKE_READ_TIMEOUT`]）：开启 TCP_NODELAY + 设置写超时 → 读对端握手 +
/// 校验（[`validate_client_handshake`]）→ 回己方握手 → 清读超时
/// （指令阶段**不设读超时**：沉默 ≠ 断开）。失败返回（原因, 原 socket）供调用方
/// 拒连 shutdown。
#[allow(clippy::too_many_arguments)]
fn prepare_connection(
    stream: TcpStream,
    seats: u8,
    map: &crate::map::MapData,
    rules: &Ruleset,
    teams: &TeamAssignment,
    allow_players: bool,
    handshake_total: Duration,
) -> Result<Prepared, (String, TcpStream)> {
    let _ = stream.set_nodelay(true);
    // 写超时覆盖握手回执与后续全部观察帧（对端不读 → 2s 内报错返回）。
    if let Err(e) = stream.set_write_timeout(Some(WRITE_TIMEOUT)) {
        return Err((format!("设置写超时失败: {e}"), stream));
    }
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(e) => return Err((format!("复制读句柄失败: {e}"), stream)),
    };
    let deadline = Instant::now() + handshake_total;
    let session = {
        let mut before_read =
            |left: Duration| stream.set_read_timeout(Some(left.min(HANDSHAKE_READ_TIMEOUT)));
        match read_client_handshake(
            &mut reader,
            seats,
            map,
            rules,
            teams,
            deadline,
            &mut before_read,
        ) {
            Ok(s) => s,
            Err(e) => return Err((e.to_string(), stream)),
        }
    };
    // 对局已开始：不再接受参赛席位（旁观仍可接入）。
    if !allow_players && session.role != Role::Spectator {
        return Err(("对局已开始，不再接受参赛席位".to_string(), stream));
    }
    let hs = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        teams: teams.as_slice().to_vec(),
        slot: session.slot,
        role: session.role.clone(),
    };
    if let Err(e) = reply_handshake(&stream, &hs) {
        return Err((format!("回握手失败: {e}"), stream));
    }
    // 指令阶段不设读超时：人类观战/无事可做的 Bot 长时间沉默是合法的。
    if let Err(e) = stream.set_read_timeout(None) {
        return Err((format!("清除读超时失败: {e}"), stream));
    }
    Ok(Prepared {
        session,
        stream,
        reader,
    })
}

/// 挂载已握手的连接：复制写句柄 → attach 会话 → 起读写线程（每席位独立
/// 指令通道 + 发送/读线程句柄）。
fn start_seat(
    engine: &mut Engine,
    prepared: Prepared,
    shutdown: &Arc<AtomicBool>,
    write_failed: &Arc<Mutex<BTreeSet<PlayerId>>>,
    closed: &Arc<Mutex<BTreeSet<PlayerId>>>,
) -> io::Result<(Seat, Receiver<PlayerCommand>)> {
    let writer_stream = prepared.stream.try_clone()?;
    let session = prepared.session;
    let slot = session.slot;
    engine.attach_session(session.clone());
    let (cmd_tx, cmd_rx) = mpsc::sync_channel::<PlayerCommand>(SEAT_CMD_CHANNEL_CAP);
    let reader = spawn_reader(
        prepared.reader,
        slot,
        cmd_tx,
        shutdown.clone(),
        closed.clone(),
    );
    let writer = spawn_writer(
        writer_stream,
        session.clone(),
        shutdown.clone(),
        write_failed.clone(),
    );
    Ok((
        Seat {
            session,
            stream: prepared.stream,
            writer: Some(writer),
            reader: Some(reader),
        },
        cmd_rx,
    ))
}

/// 开局前握手完成得比参赛席位晚的连接（典型是慢一拍的 Python 旁观者）：
/// 后台轮询 `hs_rx`，只把 `Role::Spectator` 转交主循环的 `spec_rx` 挂载；
/// 其余连接（对局开始后到达的参赛席位/握手失败）一律关闭。
fn spawn_pending_spec_forwarder(
    hs_rx: Receiver<Result<Prepared, (String, TcpStream)>>,
    spec_tx: Sender<Prepared>,
    shutdown: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while !shutdown.load(Ordering::SeqCst) {
            match hs_rx.try_recv() {
                Ok(Ok(prepared)) => {
                    if prepared.session.role == Role::Spectator {
                        if spec_tx.send(prepared).is_err() {
                            return;
                        }
                    } else {
                        let slot = prepared.session.slot;
                        println!("[host] 拒绝连接: 对局已开始，仅接受旁观连接（slot {slot}）");
                        let _ = prepared.stream.shutdown(Shutdown::Both);
                    }
                }
                Ok(Err((msg, stream))) => {
                    println!("[host] 拒绝连接: {msg}");
                    let _ = stream.shutdown(Shutdown::Both);
                }
                Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(2)),
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
    })
}

/// 后台旁观 accept 线程：监听器非阻塞轮询；只放行 `Role::Spectator`
/// （参赛席位拒连），握手通过后经通道交给主循环挂载。`shutdown` 置位即退出。
#[allow(clippy::too_many_arguments)]
fn spawn_spectator_acceptor(
    listener: TcpListener,
    seats: u8,
    map: crate::map::MapData,
    rules: Ruleset,
    teams: TeamAssignment,
    tx: Sender<Prepared>,
    shutdown: Arc<AtomicBool>,
    handshake_total: Duration,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while !shutdown.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, peer)) => {
                    if let Err(e) = stream.set_nonblocking(false) {
                        println!("[host] 拒绝旁观连接 {peer}: 设置阻塞模式失败: {e}");
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    match prepare_connection(
                        stream,
                        seats,
                        &map,
                        &rules,
                        &teams,
                        false,
                        handshake_total,
                    ) {
                        Ok(prepared) => {
                            if tx.send(prepared).is_err() {
                                return;
                            }
                        }
                        Err((msg, stream)) => {
                            println!("[host] 拒绝旁观连接 {peer}: {msg}");
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    if !shutdown.load(Ordering::SeqCst) {
                        println!("[host] 旁观 accept 失败: {e}");
                    }
                    return;
                }
            }
        }
    })
}

/// 握手（宿主侧）：收对端一行握手（**席位 = 对端声明**）→
/// [`validate_client_handshake`] 校验（席位边界 + 角色 + 元数据九字段）→
/// 通过则返回该席位的 [`Session`]（调用方随后 `reply_handshake` 回己方一行
/// 并 `attach_session`——**校验失败即拒连：连接随手关闭、不入 sessions**）。
fn read_client_handshake(
    reader: &mut BufReader<TcpStream>,
    seats: u8,
    map: &crate::map::MapData,
    rules: &Ruleset,
    teams: &TeamAssignment,
    deadline: Instant,
    before_read: &mut dyn FnMut(Duration) -> io::Result<()>,
) -> Result<Session, HostError> {
    let line = read_line_limited(reader, MAX_LINE_BYTES, deadline, before_read)
        .map_err(|e| HostError::Wire(format!("握手读失败（超时/超长/IO）: {e}")))?
        .ok_or_else(|| HostError::Wire("对端未发握手即关闭".to_string()))?;
    let remote: Handshake = serde_json::from_str(line.trim_end_matches(['\n', '\r']))
        .map_err(|e| HostError::Wire(format!("握手解析失败: {e}")))?;
    validate_client_handshake(&remote, seats, map, rules, teams)
}

/// 有界读一行（不含无界 `read_line` 的内存风险）：最多 [`MAX_LINE_BYTES`]，
/// 读到 `\n` / EOF 为止；超长返回 [`io::ErrorKind::InvalidData`]。
///
/// `BufRead::fill_buf` 逐块消费——超长行不会先把整行读进内存再判。
/// 非 UTF-8 同样拒绝（线格式 UTF-8 契约）。
///
/// 每次 `fill_buf` 之前检查总截止时间 `deadline`；未到期时由调用方经
/// `before_read(剩余时长)` 设置单次读超时（泛型 `BufRead` 无 set_read_timeout）。
fn read_line_limited<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    deadline: Instant,
    before_read: &mut dyn FnMut(Duration) -> io::Result<()>,
) -> io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "握手总时长超限"));
        }
        before_read(left.min(HANDSHAKE_READ_TIMEOUT))?;
        let (take, newline, too_long) = {
            let available = match reader.fill_buf() {
                Ok(a) => a,
                // EINTR：保留已积累的部分行，继续读（不丢半行）。
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if available.is_empty() {
                if buf.is_empty() {
                    return Ok(None);
                }
                return String::from_utf8(buf)
                    .map(Some)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "行不是合法 UTF-8"));
            }
            let newline = available.iter().position(|&b| b == b'\n');
            let take = newline.map_or(available.len(), |i| i + 1);
            if buf.len() + take > max_bytes {
                (take, false, true)
            } else {
                buf.extend_from_slice(&available[..take]);
                (take, newline.is_some(), false)
            }
        };
        reader.consume(take);
        if too_long {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("单行超过 {max_bytes} 字节上限"),
            ));
        }
        if newline {
            return String::from_utf8(buf)
                .map(Some)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "行不是合法 UTF-8"));
        }
    }
}

/// 对端握手校验（**纯函数、零 I/O**，可单测；`read_client_handshake` 只做读行/解析）：
///
/// 1. **角色**：参赛 [`Role::Player`] 或旁观 [`Role::Spectator`]；
/// 2. **席位边界**：参赛 `slot < seats`；旁观 `slot >= seats`（独立编号，
///    不与参赛席位重叠）——越界/重叠直接拒连；
/// 3. 元数据九字段按 [`protocol::verify_handshake`] 同口径逐字段比对（构造同
///    席位/同角色期望值复用比对，任一不符即拒）。
///
/// 通过才构造 [`Session`]（参赛 [`Session::bot_player`] / 旁观
/// [`Session::spectator`]）。越界/角色用 [`HostError::Wire`]，元数据不符用
/// [`HostError::Handshake`]。
fn validate_client_handshake(
    remote: &Handshake,
    seats: u8,
    map: &crate::map::MapData,
    rules: &Ruleset,
    teams: &TeamAssignment,
) -> Result<Session, HostError> {
    let session = match remote.role {
        Role::Player => {
            if remote.slot >= seats {
                return Err(HostError::Wire(format!(
                    "席位越界拒连：对端声明 slot {}，合法参赛席位 0..{}（seats = {seats}）",
                    remote.slot,
                    seats.saturating_sub(1)
                )));
            }
            Session::bot_player(remote.slot)
        }
        Role::Spectator => {
            if remote.slot < seats {
                return Err(HostError::Wire(format!(
                    "旁观席位号冲突拒连：slot {} 落在参赛席位 0..{}；旁观须用独立编号（>= seats）",
                    remote.slot,
                    seats.saturating_sub(1)
                )));
            }
            Session::spectator(remote.slot)
        }
    };
    // 元数据校验 = verify_handshake 同口径（slot/role 由构造点定死后逐字段比对）。
    let expected = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        teams: teams.as_slice().to_vec(),
        slot: remote.slot,
        role: remote.role.clone(),
    };
    verify_handshake(&expected, remote).map_err(HostError::Handshake)?;
    Ok(session)
}

/// 握手（宿主侧）：回己方一行（同席位/同角色），供对端 [`protocol::verify_handshake`]。
fn reply_handshake(stream: &TcpStream, hs: &Handshake) -> Result<(), HostError> {
    let mut w = stream.try_clone().map_err(HostError::Io)?;
    let line =
        serde_json::to_string(hs).map_err(|e| HostError::Wire(format!("握手序列化失败: {e}")))?;
    writeln!(w, "{line}").map_err(HostError::Io)?;
    w.flush().map_err(HostError::Io)?;
    Ok(())
}

/// 每席位发送线程：出席位 [`crate::session::ObsQueue`]（满则淘汰最旧帧的宿主侧
/// 有界缓冲）→ 写 socket 一行 NDJSON。慢消费者 = 丢旧帧，绝不阻塞 tick 循环。
fn spawn_writer(
    stream: TcpStream,
    session: Session,
    shutdown: Arc<AtomicBool>,
    write_failed: Arc<Mutex<BTreeSet<PlayerId>>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut w = stream;
        loop {
            let obs = match session.obs_queue.pop() {
                Some(obs) => obs,
                None => {
                    // 停线程前把队列排空（终局帧在 shutdown 前已强制入队）。
                    if shutdown.load(Ordering::SeqCst) {
                        return;
                    }
                    // PF7：条件变量等待（push 立即唤醒；50ms 超时用于检查 shutdown）。
                    match session.obs_queue.wait_pop(Duration::from_millis(50)) {
                        Some(obs) => obs,
                        None => continue,
                    }
                }
            };
            let Ok(line) = serde_json::to_string(&obs) else {
                continue;
            };
            if writeln!(w, "{line}").is_err() || w.flush().is_err() {
                // 写超时/错误 = 对端不读/已断开：登记写失败（主循环每 tick
                // 消费：踢席位 + mark_disconnected + 停止产帧），不重试阻塞。
                println!(
                    "[host] 席位 {} 写出失败/超时，丢弃帧并断开该席位",
                    session.slot
                );
                write_failed
                    .lock()
                    .expect("write_failed 锁中毒（持有者 panic），按 bug 处理")
                    .insert(session.slot);
                return;
            }
        }
    })
}

/// 读线程循环体（泛型 `BufRead` 便于单测）：socket 行 → [`PlayerCommand`] →
/// 席位通道（满则**阻塞发送** = 自身背压，不丢指令不影响他人）；EOF/读错误/
/// 线格式违规时**先登记 closed 集合**再退出（主循环每 tick 消费）。
fn reader_loop<R: BufRead>(
    r: &mut R,
    slot: PlayerId,
    tx: SyncSender<PlayerCommand>,
    closed: &Mutex<BTreeSet<PlayerId>>,
    shutdown: &AtomicBool,
) {
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        match read_command(r) {
            ReadAction::Cmd(cmd) => {
                if tx.send(cmd).is_err() {
                    // 主循环结束 / 接收端已 drop：退出。
                    return;
                }
            }
            // EOF / 读错误 / 线格式违规。
            ReadAction::Closed => {
                closed
                    .lock()
                    .expect("closed 锁中毒（持有者 panic），按 bug 处理")
                    .insert(slot);
                return;
            }
        }
    }
}

/// 每席位读线程：socket 行 → [`PlayerCommand`] → 该席位独立通道。**死亡 = EOF/
/// 读错误**（沉默不判死；指令行无读超时）。接手握手阶段的同一个 [`BufReader`]
/// （缓冲字节不丢）。
fn spawn_reader(
    mut r: BufReader<TcpStream>,
    slot: PlayerId,
    tx: SyncSender<PlayerCommand>,
    shutdown: Arc<AtomicBool>,
    closed: Arc<Mutex<BTreeSet<PlayerId>>>,
) -> JoinHandle<()> {
    thread::spawn(move || reader_loop(&mut r, slot, tx, &closed, &shutdown))
}

/// 排序取 p50/p95/max（毫秒）。
fn step_stats(samples: &mut [f64]) -> Option<crate::host::StepStats> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = |q: f64| {
        let idx = ((samples.len() as f64 - 1.0) * q).round() as usize;
        samples[idx]
    };
    Some(crate::host::StepStats {
        p50_ms: at(0.50),
        p95_ms: at(0.95),
        max_ms: *samples.last().unwrap_or(&0.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{m0_map, m0_rules};
    use protocol::{CommandKind, HandshakeError};
    use std::path::PathBuf;

    /// 与宿主权威口径一致的对端握手（合法默认样本；各测试按需篡改）。
    fn valid_handshake(slot: u8) -> Handshake {
        let map = m0_map();
        let rules = m0_rules();
        Handshake {
            engine_version: ENGINE_VERSION.to_string(),
            ruleset_hash: rules.hash(),
            map_hash: map.hash(),
            coord_scale: COORD_SCALE as u32,
            hp_scale: HP_SCALE as u32,
            money_scale: MONEY_SCALE as u32,
            tick_hz: rules.tick_hz,
            teams: Vec::new(),
            slot,
            role: Role::Player,
        }
    }

    /// 旁观握手（角色 = Spectator，其余同权威口径）。
    fn spectator_handshake(slot: u8) -> Handshake {
        let mut hs = valid_handshake(slot);
        hs.role = Role::Spectator;
        hs
    }

    /// 席位边界：对端声明 `slot >= seats` 一律拒连（否则会挂成幽灵席位），
    /// 错误信息须点明声明值与合法区间。
    #[test]
    fn test_declared_slot_beyond_seats_is_rejected() {
        let map = m0_map();
        let rules = m0_rules();
        for slot in [2u8, 3, 255] {
            let err = validate_client_handshake(
                &valid_handshake(slot),
                2,
                &map,
                &rules,
                &TeamAssignment::default(),
            )
            .expect_err("越界席位必须拒连");
            match err {
                HostError::Wire(msg) => {
                    assert!(msg.contains("越界"), "错误信息须点明越界: {msg}");
                    assert!(msg.contains(&slot.to_string()), "错误信息须报声明值: {msg}");
                }
                other => panic!("越界应为 Wire（显式报错），实际: {other:?}"),
            }
        }
        // seats = 1 → 唯一合法席位是 0；slot 1 即越界。
        assert!(validate_client_handshake(
            &valid_handshake(1),
            1,
            &map,
            &rules,
            &TeamAssignment::default()
        )
        .is_err());
    }

    /// 合法区间（0..seats）放行，返回同席位 Player 会话（边界 seats-1 不误拒）。
    #[test]
    fn test_slot_within_seats_is_accepted() {
        let map = m0_map();
        let rules = m0_rules();
        for slot in [0u8, 1] {
            let session = validate_client_handshake(
                &valid_handshake(slot),
                2,
                &map,
                &rules,
                &TeamAssignment::default(),
            )
            .expect("区间内席位应通过");
            assert_eq!(session.slot, slot);
            assert_eq!(session.role, Role::Player);
        }
    }

    /// 旁观席位：独立编号（`slot >= seats`）放行、挂 Spectator 会话；
    /// 落在参赛席位区间 → 拒连（不占参赛席位号）。
    #[test]
    fn test_spectator_slot_uses_independent_numbering() {
        let map = m0_map();
        let rules = m0_rules();
        for slot in [2u8, 8, 255] {
            let session = validate_client_handshake(
                &spectator_handshake(slot),
                2,
                &map,
                &rules,
                &TeamAssignment::default(),
            )
            .expect("旁观独立编号应通过");
            assert_eq!(session.slot, slot);
            assert_eq!(session.role, Role::Spectator);
        }
        for slot in [0u8, 1] {
            let err = validate_client_handshake(
                &spectator_handshake(slot),
                2,
                &map,
                &rules,
                &TeamAssignment::default(),
            )
            .expect_err("旁观不得占用参赛席位号");
            match err {
                HostError::Wire(msg) => assert!(msg.contains("旁观"), "须点明旁观编号约束: {msg}"),
                other => panic!("应为 Wire，实际: {other:?}"),
            }
        }
    }

    /// 队伍配置不符：拒连（防止旧 Bot 误入 1v4）。
    #[test]
    fn test_handshake_teams_mismatch_rejected() {
        let map = m0_map();
        let rules = m0_rules();
        let teams = TeamAssignment::new(vec![0, 1]).expect("队伍映射");
        let err = validate_client_handshake(&valid_handshake(0), 2, &map, &rules, &teams)
            .expect_err("teams 不一致必须拒连");
        assert!(
            matches!(err, HostError::Handshake(HandshakeError::TeamsMismatch)),
            "应为 TeamsMismatch，得到 {err:?}"
        );
    }

    /// 元数据仍按 `verify_handshake` 同口径拒连（抽取纯函数后不放宽）。
    #[test]
    fn test_metadata_mismatch_is_rejected() {
        let map = m0_map();
        let rules = m0_rules();
        let mut hs = valid_handshake(0);
        hs.map_hash = "map-OLD".to_string();
        assert!(matches!(
            validate_client_handshake(&hs, 2, &map, &rules, &TeamAssignment::default()),
            Err(HostError::Handshake(HandshakeError::MapMismatch))
        ));
    }

    fn read_line_default<R: BufRead>(r: &mut R, max: usize) -> io::Result<Option<String>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut noop = |_left: Duration| -> io::Result<()> { Ok(()) };
        read_line_limited(r, max, deadline, &mut noop)
    }

    /// 有界读行：正常多行 / 行尾 CRLF / EOF 最后一行无换行 / 空输入。
    #[test]
    fn test_read_line_limited_reads_lines_and_eof() {
        let data = b"one\nsecond\r\nlast";
        let mut r = BufReader::new(std::io::Cursor::new(&data[..]));
        assert_eq!(
            read_line_default(&mut r, 64).unwrap().as_deref(),
            Some("one\n")
        );
        assert_eq!(
            read_line_default(&mut r, 64).unwrap().as_deref(),
            Some("second\r\n")
        );
        assert_eq!(
            read_line_default(&mut r, 64).unwrap().as_deref(),
            Some("last")
        );
        assert_eq!(read_line_default(&mut r, 64).unwrap(), None);
    }

    /// 单行超过上限 → `InvalidData`（不把无界数据读进内存）。
    #[test]
    fn test_read_line_limited_rejects_overlong_line() {
        let data = vec![b'a'; 9];
        let mut r = BufReader::new(std::io::Cursor::new(data));
        let err = read_line_default(&mut r, 8).expect_err("超长行必须拒绝");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    /// 非 UTF-8 行 → `InvalidData`（线格式 UTF-8 契约）。
    #[test]
    fn test_read_line_limited_rejects_non_utf8() {
        let data = [0xff, 0xfe, b'\n'];
        let mut r = BufReader::new(std::io::Cursor::new(&data[..]));
        let err = read_line_default(&mut r, 64).expect_err("非 UTF-8 必须拒绝");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    /// H3：慢速逐字节发送 + 无换行，必须在总截止时间返回 TimedOut（而非永等）。
    #[test]
    fn test_read_line_limited_respects_total_deadline() {
        struct OneByte;
        impl io::Read for OneByte {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = b'a';
                Ok(1)
            }
        }
        impl BufRead for OneByte {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                Ok(b"a")
            }
            fn consume(&mut self, _amt: usize) {}
        }
        let mut r = OneByte;
        let deadline = Instant::now() + Duration::from_millis(50);
        let mut before = |_left: Duration| -> io::Result<()> {
            thread::sleep(Duration::from_millis(10));
            Ok(())
        };
        let start = Instant::now();
        let err = read_line_limited(&mut r, 64, deadline, &mut before)
            .expect_err("总时长超限必须 TimedOut");
        let elapsed = start.elapsed();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "超时错误种类");
        assert!(
            elapsed >= Duration::from_millis(40) && elapsed <= Duration::from_millis(150),
            "应在约 50ms 截止附近返回，实际 {elapsed:?}"
        );
    }

    /// H3：截止时间前正常读到一行，行为与旧实现一致。
    #[test]
    fn test_read_line_limited_ok_before_deadline() {
        let data = b"hello\n";
        let mut r = BufReader::new(std::io::Cursor::new(&data[..]));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut before = |_left: Duration| -> io::Result<()> { Ok(()) };
        assert_eq!(
            read_line_limited(&mut r, 64, deadline, &mut before)
                .unwrap()
                .as_deref(),
            Some("hello\n")
        );
    }

    /// 沉默 ≠ 断开：暂时不可读（WouldBlock/TimedOut）必须继续等，不能返回 Closed；
    /// 沉默 N 次后到达的合法指令照常读出。
    #[test]
    fn test_silent_connection_is_not_disconnected() {
        struct Flaky {
            inner: std::io::Cursor<Vec<u8>>,
            block_remaining: usize,
        }
        impl io::Read for Flaky {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.block_remaining > 0 {
                    self.block_remaining -= 1;
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "沉默（暂无数据）",
                    ));
                }
                self.inner.read(buf)
            }
        }
        impl BufRead for Flaky {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                if self.block_remaining > 0 {
                    self.block_remaining -= 1;
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "沉默（暂无数据）",
                    ));
                }
                self.inner.fill_buf()
            }
            fn consume(&mut self, amt: usize) {
                self.inner.consume(amt)
            }
        }
        let mut r = Flaky {
            inner: std::io::Cursor::new(
                b"{\"player\":0,\"seq\":1,\"tick\":0,\"kind\":{\"Stop\":{\"units\":[]}}}\n"
                    .to_vec(),
            ),
            block_remaining: 5,
        };
        match read_command(&mut r) {
            ReadAction::Cmd(cmd) => assert_eq!(cmd.kind, CommandKind::Stop { units: vec![] }),
            ReadAction::Closed => panic!("沉默 5 次后仍应继续等，不能按断开处理"),
        }
    }

    /// EOF 才是断开。
    #[test]
    fn test_eof_is_disconnected() {
        let mut r = BufReader::new(std::io::Cursor::new(Vec::<u8>::new()));
        assert_eq!(read_command(&mut r), ReadAction::Closed);
    }

    /// 写失败 → 该席位被 kick + mark_disconnected（离场事件入账本） +
    /// 不再产帧入其队列（只推存活席位）。
    #[test]
    fn test_write_failure_kicks_and_stops_frames() {
        let mut engine =
            Engine::new(EngineConfig::default(), 7, m0_map(), m0_rules()).expect("构造引擎");
        let sessions = [Session::bot_player(0), Session::bot_player(1)];
        for s in &sessions {
            engine.attach_session(s.clone());
        }
        let mut kicked = BTreeSet::new();
        assert!(
            kick_seat(&mut engine, &mut kicked, 0),
            "首次写失败必须踢席位"
        );
        assert!(!kick_seat(&mut engine, &mut kicked, 0), "重复上报幂等");
        engine.step();
        assert_eq!(
            engine
                .applied_log()
                .last()
                .expect("step 必有账本")
                .disconnected,
            vec![0],
            "写失败必须登记离场事件（终局按 disconnect 裁决）"
        );
        push_frames(&engine, sessions.iter(), &kicked);
        assert_eq!(sessions[0].obs_queue.len(), 0, "死席位不再产帧");
        assert_eq!(sessions[1].obs_queue.len(), 1, "存活席位照常收帧");
    }

    /// 收尾 shutdown 决策 = 已踢 ∪ 写失败（升序去重）；两者都空 = 不提前关
    /// 任何正常席位（终局帧仍尽力投递）。
    #[test]
    fn test_seats_to_shutdown_union_sorted() {
        let mut kicked = BTreeSet::new();
        kicked.insert(2u8);
        kicked.insert(0u8);
        let mut write_failed = BTreeSet::new();
        write_failed.insert(1u8);
        write_failed.insert(0u8);
        assert_eq!(seats_to_shutdown(&kicked, &write_failed), vec![0, 1, 2]);
        assert!(seats_to_shutdown(&BTreeSet::new(), &BTreeSet::new()).is_empty());
    }

    fn dummy_cmd(player: PlayerId, seq: u64) -> PlayerCommand {
        PlayerCommand {
            player,
            seq,
            tick: 0,
            kind: CommandKind::Stop { units: vec![] },
        }
    }

    fn temp_log(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "tcp_host_test_{}_{}.ndjson",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn spawn_host_on_listener_opts(
        listener: TcpListener,
        seats: u8,
        ticks: u64,
        realtime: bool,
        log: Option<PathBuf>,
        timeouts: HostTimeouts,
    ) -> JoinHandle<Result<RunSummary, HostError>> {
        thread::spawn(move || {
            run_tcp_host_on(
                listener,
                EngineConfig::default(),
                7,
                ticks,
                log.as_deref(),
                seats,
                realtime,
                1.0,
                m0_map(),
                m0_rules(),
                TeamAssignment::default(),
                timeouts,
                &[],
                None,
            )
        })
    }

    fn spawn_host_on_listener(
        listener: TcpListener,
        seats: u8,
        ticks: u64,
        realtime: bool,
        log: &Path,
        timeouts: HostTimeouts,
    ) -> JoinHandle<Result<RunSummary, HostError>> {
        spawn_host_on_listener_opts(listener, seats, ticks, realtime, Some(log.to_path_buf()), timeouts)
    }

    /// 真实客户端握手辅助：发本地握手一行、读宿主回执并校验，返回读端。
    fn client_handshake(
        addr: std::net::SocketAddr,
        hs: &Handshake,
        timeout: Duration,
    ) -> io::Result<BufReader<TcpStream>> {
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        let mut writer = stream.try_clone()?;
        let line =
            serde_json::to_string(hs).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        writeln!(writer, "{line}")?;
        writer.flush()?;
        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        if reader.read_line(&mut reply)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "宿主未回握手即关闭",
            ));
        }
        let remote: Handshake = serde_json::from_str(reply.trim_end())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        verify_handshake(hs, &remote)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
        reader.get_ref().set_read_timeout(None)?;
        Ok(reader)
    }

    /// H1：命令通道已满时读端 EOF 仍须把席位记入 closed 集合（关闭事件不丢失）。
    #[test]
    fn test_closed_seat_recorded_even_when_event_channel_full() {
        let (tx, rx) = mpsc::sync_channel::<PlayerCommand>(1);
        tx.try_send(dummy_cmd(3, 1))
            .expect("先塞满容量 1 的命令通道");
        assert!(rx.try_recv().is_ok(), "取出占位后再塞满");
        let _ = tx.try_send(dummy_cmd(3, 2)); // 通道保持满（rx 存活不消费）
        let closed = Mutex::new(BTreeSet::new());
        let shutdown = AtomicBool::new(false);
        let mut reader = BufReader::new(io::Cursor::new(Vec::<u8>::new()));
        reader_loop(&mut reader, 3, tx, &closed, &shutdown);
        assert!(
            closed.lock().unwrap().contains(&3),
            "EOF 必须登记 closed 集合"
        );
        drop(rx);
    }

    /// H1：closed 兜底集合按 tick 消费，已踢席位不重复返回。
    #[test]
    fn test_closed_set_consumed_once_per_tick() {
        let closed = Mutex::new(BTreeSet::from([3u8]));
        let mut kicked = BTreeSet::new();
        assert_eq!(take_new_closed(&closed, &kicked), vec![3]);
        kicked.insert(3);
        assert!(
            take_new_closed(&closed, &kicked).is_empty(),
            "已加入 kicked 后不再返回"
        );
    }

    /// H2：单席位洪泛不影响其他席位，且每 tick 每席位处理量有上限。
    #[test]
    fn test_flooding_seat_does_not_starve_others() {
        let (tx0, rx0) = mpsc::sync_channel::<PlayerCommand>(10_000);
        for seq in 0..10_000u64 {
            tx0.try_send(dummy_cmd(0, seq)).expect("塞入席位 0");
        }
        let (tx1, rx1) = mpsc::sync_channel::<PlayerCommand>(4);
        for seq in 0..3u64 {
            tx1.try_send(dummy_cmd(1, seq)).expect("塞入席位 1");
        }
        let rxs = vec![(0u8, rx0), (1u8, rx1)];
        let got = drain_seat_commands(&rxs, 2048);
        let seat0 = got.iter().filter(|(s, _)| *s == 0).count();
        let seat1 = got.iter().filter(|(s, _)| *s == 1).count();
        assert_eq!(seat0, 2048, "席位 0 每 tick 取到上限");
        assert_eq!(seat1, 3, "席位 1 的 3 条全部被处理，不被洪泛饿死");
        let mut remaining0 = 0usize;
        while rxs[0].1.try_recv().is_ok() {
            remaining0 += 1;
        }
        assert_eq!(
            remaining0,
            10_000 - 2048,
            "席位 0 剩余 7952 条留到下一 tick"
        );
    }

    /// H2：跨席位按席位号升序，席位内按到达序。
    #[test]
    fn test_drain_seat_commands_order_is_slot_then_arrival() {
        let (tx1, rx1) = mpsc::sync_channel::<PlayerCommand>(4);
        let (tx0, rx0) = mpsc::sync_channel::<PlayerCommand>(4);
        tx1.try_send(dummy_cmd(1, 10)).unwrap();
        tx1.try_send(dummy_cmd(1, 11)).unwrap();
        tx0.try_send(dummy_cmd(0, 20)).unwrap();
        tx0.try_send(dummy_cmd(0, 21)).unwrap();
        // 故意倒序传入：结果仍按席位号升序。
        let rxs = vec![(1u8, rx1), (0u8, rx0)];
        let got = drain_seat_commands(&rxs, 2048);
        let slots: Vec<PlayerId> = got.iter().map(|(s, _)| *s).collect();
        let seqs: Vec<u64> = got.iter().map(|(_, c)| c.seq).collect();
        assert_eq!(slots, vec![0, 0, 1, 1]);
        assert_eq!(seqs, vec![20, 21, 10, 11], "席位内保持到达序");
    }

    /// H2：读线程对满通道阻塞发送而不丢指令，消费端启动后全部按序收到。
    #[test]
    fn test_reader_blocks_instead_of_dropping() {
        let lines: String = (1..=5u64)
            .map(|seq| serde_json::to_string(&dummy_cmd(0, seq)).unwrap() + "\n")
            .collect();
        let (tx, rx) = mpsc::sync_channel::<PlayerCommand>(2);
        let closed = Arc::new(Mutex::new(BTreeSet::new()));
        let closed_thread = closed.clone();
        let handle = thread::spawn(move || {
            let shutdown = Arc::new(AtomicBool::new(false));
            let mut r = BufReader::new(io::Cursor::new(lines.into_bytes()));
            reader_loop(&mut r, 0, tx, &closed_thread, &shutdown);
        });
        // 200ms 后才开始消费：期间读线程应阻塞在 send，不丢数据。
        thread::sleep(Duration::from_millis(200));
        let mut seqs = Vec::new();
        for _ in 0..5 {
            let cmd = rx
                .recv_timeout(Duration::from_millis(500))
                .expect("所有 5 条都应收到");
            seqs.push(cmd.seq);
        }
        handle.join().expect("读线程结束");
        assert_eq!(seqs, vec![1, 2, 3, 4, 5], "阻塞发送不丢指令且保序");
        // 5 行读完后读桩到达 EOF，仍应按离场登记（数据未丢）。
        assert!(closed.lock().unwrap().contains(&0));
    }

    /// H2：主循环结束 drop 接收端后，阻塞在 send 的读线程必须退出。
    #[test]
    fn test_reader_exits_when_receiver_dropped() {
        let lines: String = (1..=5u64)
            .map(|seq| serde_json::to_string(&dummy_cmd(0, seq)).unwrap() + "\n")
            .collect();
        let (tx, rx) = mpsc::sync_channel::<PlayerCommand>(1);
        let closed = Arc::new(Mutex::new(BTreeSet::new()));
        let closed_thread = closed.clone();
        let handle = thread::spawn(move || {
            let shutdown = Arc::new(AtomicBool::new(false));
            let mut r = BufReader::new(io::Cursor::new(lines.into_bytes()));
            reader_loop(&mut r, 0, tx, &closed_thread, &shutdown);
        });
        thread::sleep(Duration::from_millis(30));
        assert!(!handle.is_finished(), "填满容量 1 后应阻塞在 send");
        drop(rx);
        let deadline = Instant::now() + Duration::from_millis(100);
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(handle.is_finished(), "drop 接收端后读线程应在 100ms 内退出");
        handle.join().expect("读线程正常退出");
    }

    /// H3：慢速客户端不阻塞开局前 accept 总期限。
    #[test]
    fn test_slow_handshake_does_not_block_accept_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let log = temp_log("slow_accept_deadline");
        let host = spawn_host_on_listener(
            listener,
            1,
            10,
            false,
            &log,
            HostTimeouts {
                accept: Duration::from_millis(300),
                drain: Duration::from_millis(300),
                handshake_total: Duration::from_secs(5),
            },
        );
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let start = Instant::now();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).expect("connect");
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                if stream.write_all(b"x").is_err() {
                    break;
                }
                let _ = stream.flush();
                thread::sleep(Duration::from_millis(100));
            }
        });
        let res = host.join().expect("host thread");
        let elapsed = start.elapsed();
        let _ = stop_tx.send(());
        let _ = client.join();
        let _ = std::fs::remove_file(&log);
        match res {
            Err(HostError::Wire(msg)) => {
                assert!(
                    msg.contains("等待参赛席位连接超时"),
                    "错误信息应点明超时: {msg}"
                )
            }
            other => panic!("应返回等待连接超时 Wire 错误，实际: {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(1),
            "慢连接不得拖过 ACCEPT_TIMEOUT：{elapsed:?}"
        );
    }

    /// H3：一个慢连接挂起时，正常客户端仍应被接受并完成握手。
    #[test]
    fn test_good_client_accepted_while_slow_client_hangs() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let log = temp_log("good_while_slow");
        let host = spawn_host_on_listener(
            listener,
            1,
            1,
            false,
            &log,
            HostTimeouts {
                accept: Duration::from_millis(800),
                drain: Duration::from_millis(300),
                handshake_total: Duration::from_secs(3),
            },
        );
        let mut slow = TcpStream::connect(addr).expect("slow connect");
        let _ = slow.write_all(b"x");
        let _ = slow.flush();
        let reader = client_handshake(addr, &valid_handshake(0), Duration::from_secs(1))
            .expect("正常客户端应握手成功（不被慢连接阻塞）");
        let res = host.join().expect("host thread");
        let _ = std::fs::remove_file(&log);
        let summary = res.expect("宿主应正常完成");
        assert_eq!(summary.ticks, 1);
        drop(reader);
        drop(slow);
    }

    /// 旁观者在开局前已连上、但握手比参赛席位慢（Python 旁观 vs Rust Bot）：
    /// 参赛席位到齐后仍须被挂载并收到观察帧，不能随预开局 hs_rx 一起丢弃。
    #[test]
    fn test_late_pregame_spectator_handshake_is_still_admitted() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let log = temp_log("late_pregame_spectator");
        let host = spawn_host_on_listener(
            listener,
            2,
            10,
            true,
            &log,
            HostTimeouts {
                accept: Duration::from_secs(2),
                drain: Duration::from_millis(300),
                handshake_total: Duration::from_secs(2),
            },
        );
        // 旁观者先连上但不发握手（模拟慢速客户端）。
        let mut spec = TcpStream::connect(addr).expect("spectator connect");
        spec.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("read timeout");
        thread::sleep(Duration::from_millis(40));
        // 两个参赛席位快速完成握手 → 预开局 accept 循环退出（此时旁观握手线程仍在阻塞读）。
        let _p0 = client_handshake(addr, &valid_handshake(0), Duration::from_secs(1))
            .expect("seat 0 handshake");
        let _p1 = client_handshake(addr, &valid_handshake(1), Duration::from_secs(1))
            .expect("seat 1 handshake");
        thread::sleep(Duration::from_millis(20));
        // 旁观者现在才发送握手：仍应收到握手回执与至少一帧观察。
        let spec_hs = spectator_handshake(9);
        let hs_line = serde_json::to_string(&spec_hs).expect("serialize");
        writeln!(spec, "{hs_line}").expect("write spectator handshake");
        spec.flush().expect("flush spectator handshake");
        let mut reader = BufReader::new(spec);
        let mut reply = String::new();
        reader.read_line(&mut reply).expect("spectator handshake reply");
        let remote: Handshake =
            serde_json::from_str(reply.trim_end()).expect("parse spectator reply");
        verify_handshake(&spec_hs, &remote).expect("spectator handshake verified");
        let mut obs_line = String::new();
        reader
            .read_line(&mut obs_line)
            .expect("spectator should receive an observation frame");
        assert!(!obs_line.is_empty(), "旁观连接不应被静默丢弃");
        let obs: protocol::Observation =
            serde_json::from_str(obs_line.trim_end()).expect("parse observation");
        assert!(obs.tick <= 10, "首帧应在对局内: tick={}", obs.tick);
        let res = host.join().expect("host thread");
        let _ = std::fs::remove_file(&log);
        let summary = res.expect("宿主应正常完成");
        assert_eq!(summary.ticks, 10);
    }

    /// 多席位（3 席 FFA）只淘汰指定席位不会产生 end_state，但该席位离场后
    /// `should_stop` 必须让宿主收尾（否则客户端退出会一直等 AI 打完）。
    #[test]
    fn should_stop_on_seat_leave_without_end_state() {
        let map_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/maps/arena_128_3p.toml");
        let (map, rules) = crate::host::load_data(&map_path).expect("load 3p map");
        let cfg = EngineConfig {
            tick_hz: rules.tick_hz,
            keep_applied_log: false,
            ..Default::default()
        };
        let mut engine =
            Engine::new_with_teams(cfg, 7, map, rules, TeamAssignment::ffa(3)).expect("engine");
        let s0 = Session::bot_player(0);
        engine.attach_session(s0.clone());
        engine
            .submit(
                &s0,
                PlayerCommand {
                    player: 0,
                    seq: 1,
                    tick: 0,
                    kind: CommandKind::Resign,
                },
            )
            .expect("submit resign");
        engine.step();
        assert!(engine.end_state().is_none(), "3 席 FFA 只淘汰一席不应终局");
        assert!(engine.eliminated().contains_key(&0));
        assert!(should_stop(&engine, Some(0)));
        assert!(!should_stop(&engine, None));
        assert!(!should_stop(&engine, Some(1)));
    }

    /// `--stop-on-seat-leave` 真正接到宿主主循环：3 席 FFA 手动 Resign 席位 0 后
    /// 宿主提前退出、无 end_state，不必等满 ticks。
    #[test]
    fn stop_on_seat_leave_exits_host_loop_without_end_state() {
        let map_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/maps/arena_128_3p.toml");
        let (map, rules) = crate::host::load_data(&map_path).expect("load 3p");
        let teams = TeamAssignment::ffa(3);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let log = temp_log("stop_on_leave_loop");
        let cfg = EngineConfig {
            tick_hz: rules.tick_hz,
            ..Default::default()
        };
        let map_h = map.clone();
        let rules_h = rules.clone();
        let teams_h = teams.clone();
        let log_h = log.clone();
        let host = thread::spawn(move || {
            run_tcp_host_on(
                listener,
                cfg,
                7,
                400,
                Some(&log_h),
                3,
                true,
                20.0,
                map_h,
                rules_h,
                teams_h,
                HostTimeouts {
                    accept: Duration::from_secs(2),
                    drain: Duration::from_millis(200),
                    handshake_total: Duration::from_secs(2),
                },
                &[],
                Some(0),
            )
        });
        let mk_hs = |slot: u8| Handshake {
            engine_version: ENGINE_VERSION.to_string(),
            ruleset_hash: rules.hash(),
            map_hash: map.hash(),
            coord_scale: COORD_SCALE as u32,
            hp_scale: HP_SCALE as u32,
            money_scale: MONEY_SCALE as u32,
            tick_hz: rules.tick_hz,
            teams: teams.as_slice().to_vec(),
            slot,
            role: Role::Player,
        };
        let mut r0 = client_handshake(addr, &mk_hs(0), Duration::from_secs(1)).expect("hs0");
        let _r1 = client_handshake(addr, &mk_hs(1), Duration::from_secs(1)).expect("hs1");
        let _r2 = client_handshake(addr, &mk_hs(2), Duration::from_secs(1)).expect("hs2");
        let resign = "{\"player\":0,\"seq\":1,\"tick\":0,\"kind\":\"Resign\"}\n";
        r0.get_mut().write_all(resign.as_bytes()).expect("write resign");
        r0.get_mut().flush().expect("flush resign");
        let summary = host.join().expect("host").expect("ok");
        assert_eq!(summary.end_state, None, "3 席 FFA 只淘汰一席不产生 end_state");
        assert!(summary.ticks < 400, "应提前停止，实际 ticks={}", summary.ticks);
        let opened = CommandLog::open(&log, &summary.meta).expect("open log");
        assert_eq!(opened.tick_records().len() as u64, summary.ticks);
        let _ = std::fs::remove_file(&log);
    }

    /// 无 `--log` 时不创建文件也能跑完；录制开启时日志完整且能通过 open 校验。
    #[test]
    fn host_runs_without_log_and_writes_complete_log_when_enabled() {
        // 1) 不录制
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let host = spawn_host_on_listener_opts(
            listener,
            1,
            2,
            false,
            None,
            HostTimeouts {
                accept: Duration::from_secs(2),
                drain: Duration::from_millis(200),
                handshake_total: Duration::from_secs(2),
            },
        );
        let _r = client_handshake(addr, &valid_handshake(0), Duration::from_secs(1))
            .expect("handshake");
        let summary = host.join().expect("host").expect("ok");
        assert_eq!(summary.ticks, 2);
        assert_eq!(summary.meta.seed, 7, "无日志路径仍正常产出摘要元数据");

        // 2) 录制
        let listener2 = TcpListener::bind("127.0.0.1:0").expect("bind2");
        let addr2 = listener2.local_addr().expect("addr2");
        let log = temp_log("flush_complete");
        let host2 = spawn_host_on_listener_opts(
            listener2,
            1,
            2,
            false,
            Some(log.clone()),
            HostTimeouts {
                accept: Duration::from_secs(2),
                drain: Duration::from_millis(200),
                handshake_total: Duration::from_secs(2),
            },
        );
        let _r2 = client_handshake(addr2, &valid_handshake(0), Duration::from_secs(1))
            .expect("handshake2");
        let summary2 = host2.join().expect("host2").expect("ok2");
        let opened = CommandLog::open(&log, &summary2.meta).expect("open log");
        assert_eq!(opened.tick_records().len(), 2);
        let _ = std::fs::remove_file(&log);
    }

    /// H3：join_with_timeout 对超时线程限时放弃（不永久阻塞）。
    #[test]
    fn test_join_with_timeout_gives_up() {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let h = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !s.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
        });
        let start = Instant::now();
        let joined = join_with_timeout(h, Duration::from_millis(100));
        let elapsed = start.elapsed();
        assert!(!joined, "线程未结束时超时应返回 false");
        assert!(
            elapsed <= Duration::from_millis(200),
            "等待不应超过约 100ms：{elapsed:?}"
        );
        stop.store(true, Ordering::SeqCst);
    }

    /// H4：慢读客户端不挂死宿主收尾，整体限时返回。
    #[test]
    fn test_shutdown_finishes_within_deadline_with_slow_reader() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let log = temp_log("shutdown_slow_reader");
        let start = Instant::now();
        let host = spawn_host_on_listener(
            listener,
            1,
            200,
            false,
            &log,
            HostTimeouts {
                accept: Duration::from_secs(2),
                drain: Duration::from_millis(300),
                handshake_total: Duration::from_secs(2),
            },
        );
        // 握手后从不读任何观察帧（慢消费者）。
        let reader =
            client_handshake(addr, &valid_handshake(0), Duration::from_secs(1)).expect("握手");
        let res = host.join().expect("host thread");
        let elapsed = start.elapsed();
        let _ = std::fs::remove_file(&log);
        let summary = res.expect("慢读客户端下宿主应返回 Ok(RunSummary)");
        assert_eq!(summary.ticks, 200);
        assert!(
            elapsed < Duration::from_secs(2),
            "收尾总时长应受限：{elapsed:?}"
        );
        drop(reader);
    }

    /// H4：轮询 writer 结束直到截止，返回仍未结束的句柄数。
    #[test]
    fn test_drain_deadline_helper() {
        let f1 = thread::spawn(|| {});
        let f2 = thread::spawn(|| {});
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let f3 = thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
        });
        let handles = [&f1, &f2, &f3];
        let deadline = Instant::now() + Duration::from_millis(100);
        let start = Instant::now();
        let pending = wait_writers(&handles, deadline);
        let elapsed = start.elapsed();
        assert_eq!(pending, 1, "只有永不结束的 writer 未完成");
        assert!(
            elapsed >= Duration::from_millis(80),
            "应等到接近截止时间：{elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "轮询不应拖太久：{elapsed:?}"
        );
        stop.store(true, Ordering::SeqCst);
        let _ = f1.join();
        let _ = f2.join();
        let _ = f3.join();
    }

    /// H5：只有真人席位且提交成功的 SetSpeed 才改宿主 pacing，clamp 250–5000。
    #[test]
    fn test_speed_change_human_applies() {
        let human = Session::human_player(0);
        let cmd = PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::SetSpeed { permille: 2000 },
        };
        let submitted: Result<(), SubmitError> = Ok(());
        assert_eq!(speed_change(&human, &cmd, &submitted), Some(2.0));
    }

    #[test]
    fn test_speed_change_bot_ignored() {
        let bot = Session::bot_player(0);
        let cmd = PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::SetSpeed { permille: 2000 },
        };
        let submitted: Result<(), SubmitError> = Ok(());
        assert_eq!(speed_change(&bot, &cmd, &submitted), None);
    }

    #[test]
    fn test_speed_change_failed_submit_ignored() {
        let human = Session::human_player(0);
        let cmd = PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::SetSpeed { permille: 2000 },
        };
        let submitted: Result<(), SubmitError> = Err(SubmitError::DuplicateSeq);
        assert_eq!(speed_change(&human, &cmd, &submitted), None);
    }

    #[test]
    fn test_speed_change_clamped() {
        let human = Session::human_player(0);
        let submitted: Result<(), SubmitError> = Ok(());
        let low = PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::SetSpeed { permille: 100 },
        };
        let high = PlayerCommand {
            player: 0,
            seq: 2,
            tick: 0,
            kind: CommandKind::SetSpeed { permille: 9000 },
        };
        assert_eq!(speed_change(&human, &low, &submitted), Some(0.25));
        assert_eq!(speed_change(&human, &high, &submitted), Some(5.0));
    }

    #[test]
    fn test_session_is_human_flags() {
        let human = Session::human_player(0);
        let bot = Session::bot_player(0);
        let spec = Session::spectator(0);
        assert!(human.is_human);
        assert!(!bot.is_human);
        assert!(!spec.is_human);
        assert_ne!(human, bot, "PartialEq 必须区分 is_human");
    }

    /// H7：宽限窗口席位列表只含真人参赛席位（升序）。
    #[test]
    fn test_grace_window_seats_only_humans() {
        let seats = [
            Session::human_player(0),
            Session::bot_player(1),
            Session::spectator(8),
        ];
        assert_eq!(grace_window_seats(&seats), vec![0]);
    }

    /// H7：非 realtime 或无真人时宽限为 0。
    #[test]
    fn test_grace_window_disabled_when_not_realtime() {
        let seats = [Session::human_player(0), Session::bot_player(1)];
        assert_eq!(grace_ms_for(false, &seats), 0);
        assert_eq!(
            grace_ms_for(true, &seats),
            crate::session::HUMAN_PLAYER_GRACE_MS
        );
        let bots = [Session::bot_player(0), Session::bot_player(1)];
        assert_eq!(grace_ms_for(true, &bots), 0);
    }

    /// H7：宽限窗口内只取真人席位指令，Bot 指令留在通道下一 tick 处理。
    #[test]
    fn test_bot_command_in_grace_window_deferred() {
        let (tx0, rx0) = mpsc::sync_channel::<PlayerCommand>(4);
        let (tx1, rx1) = mpsc::sync_channel::<PlayerCommand>(4);
        tx0.try_send(dummy_cmd(0, 1)).unwrap();
        tx0.try_send(dummy_cmd(0, 2)).unwrap();
        tx1.try_send(dummy_cmd(1, 3)).unwrap();
        tx1.try_send(dummy_cmd(1, 4)).unwrap();
        let rxs = vec![(0u8, rx0), (1u8, rx1)];
        let got = drain_seats(&rxs, &[0], 2048);
        assert_eq!(got.iter().map(|(s, _)| *s).collect::<Vec<_>>(), vec![0, 0]);
        assert!(got.iter().all(|(_, c)| c.player == 0));
        let got_next = drain_seats(&rxs, &[0, 1], 2048);
        assert_eq!(
            got_next.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            vec![1, 1]
        );
    }

    /// H8：极大 `--ticks` 不导致预分配溢出/巨量分配。
    #[test]
    fn test_reserve_len_caps_huge_ticks() {
        let n = reserve_len(u64::MAX, 24_000);
        assert!(n <= 1 << 20, "预分配上限 1M：{n}");
        let n2 = reserve_len(u64::MAX, u64::MAX);
        assert!(n2 <= 1 << 20, "soft_timeout 极大也不越上界：{n2}");
    }

    #[test]
    fn test_reserve_len_normal() {
        assert_eq!(reserve_len(6000, 24_000), 6000);
    }
}

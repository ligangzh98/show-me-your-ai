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
//!   （`t * tick_len`，引擎绝不读墙钟）→ 收令 [`crate::engine::Engine::submit`]
//!   入队（N = 1，下一 `step()` 生效；丢弃类 TooLate/OverCap/DuplicateSeq
//!   不中止——引擎已记空操作）→ `step()` → 逐席位推帧（[`Engine::observation`]
//!   过滤管线 → [`Engine::push_observation`]，满则丢新帧）→ 日志落盘。
//!   开局先推 **tick-0 首帧**（与 [`crate::host::run_headless`] 对齐）。
//! - **越权 = 协议违规**：`WrongRole` 由宿主处置——**踢掉该席位**
//!   （[`Engine::mark_disconnected`]，终局按 `disconnect` 裁决），世界照常推进。
//! - **死亡信号只有三种（沉默 ≠ 断开）**：**EOF/RST**、**读错误**、**写失败
//!   （含 [`WRITE_TIMEOUT`] 写超时）**。指令行**不设读超时**——人类观战 30 秒
//!   不动、官方/Python Bot 无事可做长时间不发指令都是合法沉默，**绝不当断开**。
//!   写失败 → 该席位 `kicked` + [`Engine::mark_disconnected`] + 停止产帧入其队列
//!   （发送线程经 [`SeatEvent::WriteFailed`] 上报，主循环每 tick 消费）。
//! - **不可信对端加固（最小面）**：握手行读超时 [`HANDSHAKE_READ_TIMEOUT`]、
//!   单行长度上限 [`MAX_LINE_BYTES`]（防无界 `read_line` 内存攻击）；任一违规 =
//!   拒连/断开该席位（不中止宿主）。重复 slot 声明**拒该连接并继续等待**。
//!   宿主→引擎事件通道**有界**（[`EVENT_CHANNEL_CAP`]）：满则丢弃并计数告警。
//! - **席位离场**：socket EOF / 读错误 / 写失败 → [`Engine::mark_disconnected`]——
//!   Bot 崩溃/断开**不拖死引擎**（已知债务红线），终局按 `disconnect` 裁决。
//! - **推帧 = 宿主侧有界发送缓冲**：帧入席位 [`crate::session::ObsQueue`]（容量
//!   [`crate::session::OBS_QUEUE_CAP`]，满则丢**新**帧），每席位一个**发送线程**
//!   出队写 socket（慢消费者丢帧、tick 不等——设计「帧可丢、tick 不能等」）。
//!   终局时**强制推送终局帧**（[`Engine::push_final_observation`]：淘汰最旧帧）。
//! - **关闭序（半开对端不挂死宿主）**：推终局帧 → 对已 `kicked`/`Closed`/
//!   写失败席位 `shutdown` → `join` 发送线程（[`WRITE_TIMEOUT`] 写超时保底）→
//!   `shutdown` 剩余 socket / join 读线程 → 关监听（函数返回）。
//!   **对端冻结/不读不会挂死宿主**，终局帧对正常对端仍是尽力投递。
//! - **节拍**：`realtime` = 按墙钟 `tick_hz` 推进（逻辑时钟仍是 `t * tick_len`）；
//!   缺省快跑不限速（验收/CI 用）。终局（[`Engine::end_state`]）即提前收束。
//! - 无真实 socket 的单测/集成测试仍走 [`crate::host::run_headless`] /
//!   `bot_sdk::connect_memory`（规约硬规则：集成测试不起真实 TCP）——本模块的
//!   验证 = 手动验收（真实进程对局）。

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender, TrySendError};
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

/// 握手行读超时（未认证对端不可信；超时即拒连，不拖住 accept 循环）。
pub const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// 等待参赛席位全部连上的总期限：超时返回明确 [`HostError::Wire`]（列出未连上
/// 的席位），宿主与 `scripts/run_bot_match.sh` 不会无限双挂。
pub const ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
/// 写超时（握手回执 + 全部观察帧）：对端不读则 `writeln!/flush` 最多阻塞本值
/// 即报错——发送线程**丢弃该帧、标记该席位写失败并返回**，绝不重试阻塞；
/// 宿主 join 发送线程因此不会因冻结对端而永久挂死。
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// 单行长度上限（握手/指令 NDJSON 行）：防无界 `read_line` 内存攻击。
/// 64 KiB 对合法消息（实体观察行最长，实体会被过滤到可见集）远够。
pub const MAX_LINE_BYTES: usize = 64 * 1024;
/// 宿主→引擎事件通道容量（有界）：读/写线程满则丢弃事件并计数告警，
/// 绝不阻塞模拟（拒绝指令洪泛的内存上界）。
pub const EVENT_CHANNEL_CAP: usize = 4096;

/// 读线程/发送线程 → 主循环的席位事件。
enum SeatEvent {
    /// 该席位一条指令（线格式合法；归属/角色校验走 `Engine::submit`）。
    Cmd(PlayerId, PlayerCommand),
    /// 该席位离场（**EOF / 读错误**；沉默与读超时不算断开）。
    Closed(PlayerId),
    /// 该席位写失败（含 [`WRITE_TIMEOUT`] 写超时）：kicked + `mark_disconnected`
    /// + 停止产帧（主循环每 tick 消费）。
    WriteFailed(PlayerId),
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

/// 事件入有界通道：满则丢弃并计数（首次告警），通道关闭返回 `Err`。
fn send_event(tx: &SyncSender<SeatEvent>, evt: SeatEvent, dropped: &AtomicU64) -> Result<(), ()> {
    match tx.try_send(evt) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => {
            if dropped.fetch_add(1, Ordering::Relaxed) == 0 {
                eprintln!(
                    "[host] 事件通道已满（容量 {EVENT_CHANNEL_CAP}），事件被丢弃（后续仅计数）"
                );
            }
            Ok(())
        }
        Err(TrySendError::Disconnected(_)) => Err(()),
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
        match read_line_limited(reader, MAX_LINE_BYTES) {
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
    let mut engine = Engine::new_with_teams(cfg, seed, map.clone(), rules.clone(), teams.clone())
        .map_err(HostError::Init)?;
    let meta = game_meta(seed, &cfg, &map, &rules, &teams);
    let mut log = CommandLog::create(log_path, &meta).map_err(HostError::Io)?;
    let initial_ore: u64 = map.ore.iter().map(|&v| u64::from(v)).sum();

    let listener = TcpListener::bind(listen).map_err(HostError::Io)?;
    // 非阻塞 accept：参赛席位等待有总期限，旁观者可在对局开始后继续接入。
    listener.set_nonblocking(true).map_err(HostError::Io)?;
    let (evt_tx, evt_rx) = mpsc::sync_channel::<SeatEvent>(EVENT_CHANNEL_CAP);
    let (spec_tx, spec_rx) = mpsc::channel::<Prepared>();
    let shutdown = Arc::new(AtomicBool::new(false));
    let dropped_events = Arc::new(AtomicU64::new(0));
    // 写失败席位（发送线程写超时/错误时登记；收尾 join 前据此 shutdown）。
    let write_failed: Arc<Mutex<BTreeSet<PlayerId>>> = Arc::new(Mutex::new(BTreeSet::new()));

    // 连接 + 握手（席位 = 对端声明；握手元数据 = 宿主权威口径）。
    // 不可信对端：握手失败/超时/重复 slot 一律**拒该连接并继续等待**。
    let mut seat_v: Vec<Seat> = Vec::new();
    let mut players: u8 = 0;
    let deadline = Instant::now() + ACCEPT_TIMEOUT;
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
                ACCEPT_TIMEOUT.as_secs()
            )));
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                if let Err(e) = stream.set_nonblocking(false) {
                    println!("[host] 拒绝连接 {peer}: 设置阻塞模式失败: {e}");
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                match prepare_connection(stream, seats, &map, &rules, &teams, true) {
                    Ok(prepared) => {
                        let slot = prepared.session.slot;
                        if seat_v.iter().any(|s| s.session.slot == slot) {
                            println!("[host] 拒绝连接 {peer}: 席位 {slot} 重复声明（该席位已在座）");
                            let _ = prepared.stream.shutdown(Shutdown::Both);
                            continue;
                        }
                        let is_player = prepared.session.role == Role::Player;
                        match start_seat(
                            &mut engine,
                            prepared,
                            &evt_tx,
                            &shutdown,
                            &write_failed,
                            &dropped_events,
                        ) {
                            Ok(seat) => {
                                println!("[host] 席位 {slot} 已连接（{peer}）握手通过");
                                seat_v.push(seat);
                                if is_player {
                                    players += 1;
                                }
                            }
                            Err(e) => println!("[host] 拒绝连接 {peer}: 建立发送线程失败: {e}"),
                        }
                    }
                    Err((msg, stream)) => {
                        println!("[host] 拒绝连接 {peer}: {msg}");
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(HostError::Io(e)),
        }
    }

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
    );

    let tick_len_ms = 1000 / u64::from(cfg.tick_hz);
    let mut hashes = Vec::with_capacity(ticks as usize);
    let mut step_ms: Vec<f64> = Vec::with_capacity(ticks as usize);
    let mut kicked: BTreeSet<PlayerId> = BTreeSet::new();
    let start = Instant::now();
    // **动态倍速**（游戏速度）：初值 = `--speed`，运行期由 `SetSpeed` 指令改写。
    let mut speed_now: f64 = f64::from(speed.max(0.05));
    let mut next_at = start;
    let mut ran: u64 = 0;

    for t in 0..ticks {
        engine.inject_now(t * tick_len_ms);
        // 新旁观者接入（后台 accept 线程 → 主循环挂载 + 立即推当帧）。
        while let Ok(prepared) = spec_rx.try_recv() {
            let slot = prepared.session.slot;
            if seat_v.iter().any(|s| s.session.slot == slot) {
                println!("[host] 拒绝旁观连接: 席位 {slot} 重复声明");
                let _ = prepared.stream.shutdown(Shutdown::Both);
                continue;
            }
            match start_seat(
                &mut engine,
                prepared,
                &evt_tx,
                &shutdown,
                &write_failed,
                &dropped_events,
            ) {
                Ok(seat) => {
                    let obs = engine.observation(seat.session.slot, seat.session.role.clone());
                    engine.push_observation(&seat.session.obs_queue, obs);
                    println!("[host] 旁观席位 {slot} 已连接（只读上帝视角）");
                    seat_v.push(seat);
                }
                Err(e) => println!("[host] 拒绝旁观连接: 建立发送线程失败: {e}"),
            }
        }
        // 收令/离场/写失败事件（有界通道；读线程 → 主循环）。
        while let Ok(evt) = evt_rx.try_recv() {
            match evt {
                SeatEvent::Cmd(slot, cmd) => {
                    if kicked.contains(&slot) {
                        continue;
                    }
                    let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) else {
                        continue;
                    };
                    // 游戏速度是**宿主 pacing 参数**（不是世界状态）：先摘出来，
                    // 提交成功后生效；引擎侧对该指令无世界效果（只登记 seq/日志）。
                    let speed_req = match &cmd.kind {
                        CommandKind::SetSpeed { permille } => Some(*permille),
                        _ => None,
                    };
                    let submitted = engine.submit(&seat.session, cmd);
                    if let (Some(permille), Ok(())) = (speed_req, &submitted) {
                        speed_now = (permille.clamp(250, 5_000) as f64) / 1000.0;
                        println!("[host] 席位 {slot} 设置游戏速度 {speed_now:.2}×");
                    }
                    match submitted {
                        Ok(())
                        | Err(
                            SubmitError::TooLate
                            | SubmitError::OverCap
                            | SubmitError::DuplicateSeq,
                        ) => {}
                        // 越权 = 协议违规（含旁观发指令）：踢席位。
                        Err(SubmitError::WrongRole) => {
                            if kick_seat(&mut engine, &mut kicked, slot) {
                                println!("[host] 席位 {slot} 越权提交，断开该席位");
                                let _ = seat.stream.shutdown(Shutdown::Both);
                            }
                        }
                    }
                }
                SeatEvent::Closed(slot) => {
                    if kick_seat(&mut engine, &mut kicked, slot) {
                        println!("[host] 席位 {slot} 离场（EOF/读错误）");
                    }
                }
                SeatEvent::WriteFailed(slot) => {
                    if kick_seat(&mut engine, &mut kicked, slot) {
                        println!("[host] 席位 {slot} 写出失败/超时，断开该席位");
                        if let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) {
                            let _ = seat.stream.shutdown(Shutdown::Both);
                        }
                    }
                }
            }
        }
        // 写失败兜底：事件通道满时发送线程仍登记此集合，主循环每 tick 消费。
        let failed_now: Vec<PlayerId> = write_failed
            .lock()
            .expect("write_failed 锁中毒（持有者 panic），按 bug 处理")
            .iter()
            .copied()
            .collect();
        for slot in failed_now {
            if kick_seat(&mut engine, &mut kicked, slot) {
                println!("[host] 席位 {slot} 写出失败/超时（事件兜底），断开该席位");
                if let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) {
                    let _ = seat.stream.shutdown(Shutdown::Both);
                }
            }
        }
        let tick_start = Instant::now();
        engine.step();
        // 推帧（宿主生产者口径；踢掉的席位不再收帧）。
        push_frames(&engine, seat_v.iter().map(|s| &s.session), &kicked);
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).map_err(HostError::Io)?;
        hashes.push(engine.state_hash());
        step_ms.push(tick_start.elapsed().as_secs_f64() * 1000.0);
        ran = t + 1;

        if engine.end_state().is_some() {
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

    // 终局帧：最后一条观察携带 `EndState`，强制入队（淘汰最旧帧，不被背压丢弃）。
    if engine.end_state().is_some() {
        push_final_frames(&engine, seat_v.iter().map(|s| &s.session), &kicked);
    }

    // 收尾（半开对端不挂死）：终局帧已强制入队 → 先对已踢/已离场/写失败席位
    // shutdown（唤醒可能阻塞在 write 的发送线程）→ 通知发送线程排空退出 → join；
    // 写超时 [`WRITE_TIMEOUT`] 是冻结对端的保底（join 最多多等一个写超时）。
    shutdown.store(true, Ordering::SeqCst);
    let _ = spec_handle.join();
    drop(spec_rx);
    let failed: BTreeSet<PlayerId> = write_failed
        .lock()
        .expect("write_failed 锁中毒（持有者 panic），按 bug 处理")
        .clone();
    for slot in seats_to_shutdown(&kicked, &failed) {
        if let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) {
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
    let dropped_total = dropped_events.load(Ordering::Relaxed);
    if dropped_total > 0 {
        println!("[host] 有界事件通道共丢弃 {dropped_total} 条事件（容量 {EVENT_CHANNEL_CAP}）");
    }
    let remaining_ore: u64 =
        engine.world().map.ore_amounts.values().map(|&v| u64::from(v)).sum();
    println!(
        "[host] 矿量: 初始 {initial_ore} 剩余 {remaining_ore}（默认不再生，成功标准 7）"
    );
    let step = step_stats(&mut step_ms);
    Ok(RunSummary {
        ticks: ran,
        hashes,
        meta,
        end_state: engine.end_state().cloned(),
        step,
    })
}

/// 对接入连接做握手（阻塞至多 [`HANDSHAKE_READ_TIMEOUT`]）：设置写超时/握手读超时
/// → 读对端握手 + 校验（[`validate_client_handshake`]）→ 回己方握手 → 清读超时
/// （指令阶段**不设读超时**：沉默 ≠ 断开）。失败返回（原因, 原 socket）供调用方
/// 拒连 shutdown。
fn prepare_connection(
    stream: TcpStream,
    seats: u8,
    map: &crate::map::MapData,
    rules: &Ruleset,
    teams: &TeamAssignment,
    allow_players: bool,
) -> Result<Prepared, (String, TcpStream)> {
    // 写超时覆盖握手回执与后续全部观察帧（对端不读 → 2s 内报错返回）。
    if let Err(e) = stream.set_write_timeout(Some(WRITE_TIMEOUT)) {
        return Err((format!("设置写超时失败: {e}"), stream));
    }
    if let Err(e) = stream.set_read_timeout(Some(HANDSHAKE_READ_TIMEOUT)) {
        return Err((format!("设置握手读超时失败: {e}"), stream));
    }
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(e) => return Err((format!("复制读句柄失败: {e}"), stream)),
    };
    let session = match read_client_handshake(&mut reader, seats, map, rules, teams) {
        Ok(s) => s,
        Err(e) => return Err((e.to_string(), stream)),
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
    Ok(Prepared { session, stream, reader })
}

/// 挂载已握手的连接：复制写句柄 → attach 会话 → 起读写线程。
fn start_seat(
    engine: &mut Engine,
    prepared: Prepared,
    evt_tx: &SyncSender<SeatEvent>,
    shutdown: &Arc<AtomicBool>,
    write_failed: &Arc<Mutex<BTreeSet<PlayerId>>>,
    dropped: &Arc<AtomicU64>,
) -> io::Result<Seat> {
    let writer_stream = prepared.stream.try_clone()?;
    let session = prepared.session;
    let slot = session.slot;
    engine.attach_session(session.clone());
    let reader = spawn_reader(
        prepared.reader,
        slot,
        evt_tx.clone(),
        shutdown.clone(),
        dropped.clone(),
    );
    let writer = spawn_writer(
        writer_stream,
        session.clone(),
        shutdown.clone(),
        write_failed.clone(),
        evt_tx.clone(),
        dropped.clone(),
    );
    Ok(Seat { session, stream: prepared.stream, writer: Some(writer), reader: Some(reader) })
}

/// 后台旁观 accept 线程：监听器非阻塞轮询；只放行 `Role::Spectator`
/// （参赛席位拒连），握手通过后经通道交给主循环挂载。`shutdown` 置位即退出。
fn spawn_spectator_acceptor(
    listener: TcpListener,
    seats: u8,
    map: crate::map::MapData,
    rules: Ruleset,
    teams: TeamAssignment,
    tx: Sender<Prepared>,
    shutdown: Arc<AtomicBool>,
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
                    match prepare_connection(stream, seats, &map, &rules, &teams, false) {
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
) -> Result<Session, HostError> {
    let line = read_line_limited(reader, MAX_LINE_BYTES)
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
fn read_line_limited<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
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

/// 每席位发送线程：出席位 [`crate::session::ObsQueue`]（满丢新帧的宿主侧有界
/// 缓冲）→ 写 socket 一行 NDJSON。慢消费者 = 丢帧，绝不阻塞 tick 循环。
fn spawn_writer(
    stream: TcpStream,
    session: Session,
    shutdown: Arc<AtomicBool>,
    write_failed: Arc<Mutex<BTreeSet<PlayerId>>>,
    evt_tx: SyncSender<SeatEvent>,
    dropped: Arc<AtomicU64>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut w = stream;
        loop {
            let mut drained = 0usize;
            while let Some(obs) = session.obs_queue.pop() {
                let Ok(line) = serde_json::to_string(&obs) else { continue };
                if writeln!(w, "{line}").is_err() || w.flush().is_err() {
                    // 写超时/错误 = 对端不读/已断开：登记写失败 → 上报事件
                    //（主循环踢席位 + mark_disconnected + 停止产帧），不重试阻塞。
                    println!(
                        "[host] 席位 {} 写出失败/超时，丢弃帧并断开该席位",
                        session.slot
                    );
                    write_failed
                        .lock()
                        .expect("write_failed 锁中毒（持有者 panic），按 bug 处理")
                        .insert(session.slot);
                    let _ = send_event(
                        &evt_tx,
                        SeatEvent::WriteFailed(session.slot),
                        &dropped,
                    );
                    return;
                }
                drained += 1;
            }
            // 停线程前把队列排空（终局帧在 shutdown 前已强制入队）。
            if shutdown.load(Ordering::SeqCst) {
                return;
            }
            if drained == 0 {
                thread::sleep(Duration::from_millis(1));
            }
        }
    })
}

/// 每席位读线程：socket 行 → [`PlayerCommand`] → 主循环通道。**死亡 = EOF/读错误**
/// （沉默不判死；指令行无读超时）。线格式违规/行超长 → 同样断开该席位。
/// 接手握手阶段的同一个 [`BufReader`]（缓冲字节不丢）。
fn spawn_reader(
    mut r: BufReader<TcpStream>,
    slot: PlayerId,
    tx: SyncSender<SeatEvent>,
    shutdown: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
) -> JoinHandle<()> {
    thread::spawn(move || loop {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        match read_command(&mut r) {
            ReadAction::Cmd(cmd) => {
                if send_event(&tx, SeatEvent::Cmd(slot, cmd), &dropped).is_err() {
                    return;
                }
            }
            // EOF / 读错误 / 线格式违规。
            ReadAction::Closed => {
                let _ = send_event(&tx, SeatEvent::Closed(slot), &dropped);
                return;
            }
        }
    })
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
            let err = validate_client_handshake(&valid_handshake(slot), 2, &map, &rules, &TeamAssignment::default())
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
        assert!(validate_client_handshake(&valid_handshake(1), 1, &map, &rules, &TeamAssignment::default()).is_err());
    }

    /// 合法区间（0..seats）放行，返回同席位 Player 会话（边界 seats-1 不误拒）。
    #[test]
    fn test_slot_within_seats_is_accepted() {
        let map = m0_map();
        let rules = m0_rules();
        for slot in [0u8, 1] {
            let session = validate_client_handshake(&valid_handshake(slot), 2, &map, &rules, &TeamAssignment::default())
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
            let session = validate_client_handshake(&spectator_handshake(slot), 2, &map, &rules, &TeamAssignment::default())
                .expect("旁观独立编号应通过");
            assert_eq!(session.slot, slot);
            assert_eq!(session.role, Role::Spectator);
        }
        for slot in [0u8, 1] {
            let err = validate_client_handshake(&spectator_handshake(slot), 2, &map, &rules, &TeamAssignment::default())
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

    /// 有界读行：正常多行 / 行尾 CRLF / EOF 最后一行无换行 / 空输入。
    #[test]
    fn test_read_line_limited_reads_lines_and_eof() {
        let data = b"one\nsecond\r\nlast";
        let mut r = BufReader::new(std::io::Cursor::new(&data[..]));
        assert_eq!(read_line_limited(&mut r, 64).unwrap().as_deref(), Some("one\n"));
        assert_eq!(read_line_limited(&mut r, 64).unwrap().as_deref(), Some("second\r\n"));
        assert_eq!(read_line_limited(&mut r, 64).unwrap().as_deref(), Some("last"));
        assert_eq!(read_line_limited(&mut r, 64).unwrap(), None);
    }

    /// 单行超过上限 → `InvalidData`（不把无界数据读进内存）。
    #[test]
    fn test_read_line_limited_rejects_overlong_line() {
        let data = vec![b'a'; 9];
        let mut r = BufReader::new(std::io::Cursor::new(data));
        let err = read_line_limited(&mut r, 8).expect_err("超长行必须拒绝");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    /// 非 UTF-8 行 → `InvalidData`（线格式 UTF-8 契约）。
    #[test]
    fn test_read_line_limited_rejects_non_utf8() {
        let data = [0xff, 0xfe, b'\n'];
        let mut r = BufReader::new(std::io::Cursor::new(&data[..]));
        let err = read_line_limited(&mut r, 64).expect_err("非 UTF-8 必须拒绝");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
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
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "沉默（暂无数据）"));
                }
                self.inner.read(buf)
            }
        }
        impl BufRead for Flaky {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                if self.block_remaining > 0 {
                    self.block_remaining -= 1;
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "沉默（暂无数据）"));
                }
                self.inner.fill_buf()
            }
            fn consume(&mut self, amt: usize) {
                self.inner.consume(amt)
            }
        }
        let mut r = Flaky {
            inner: std::io::Cursor::new(
                b"{\"player\":0,\"seq\":1,\"tick\":0,\"kind\":{\"Stop\":{\"units\":[]}}}\n".to_vec(),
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
        assert!(kick_seat(&mut engine, &mut kicked, 0), "首次写失败必须踢席位");
        assert!(!kick_seat(&mut engine, &mut kicked, 0), "重复上报幂等");
        engine.step();
        assert_eq!(
            engine.applied_log().last().expect("step 必有账本").disconnected,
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
}

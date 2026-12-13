//! TCP 宿主（进程外 Bot 对战的宿主侧）：NDJSON 线格式 + 握手逐字段校验 +
//! 席位会话挂载 + 逐 tick 推帧/收令——**真实第三方进程**（任意语言，
//! 如 `bots/examples/python_miner`）与官方 Bot（`bots/official`）对战的手动
//! 验收路径（设计成功标准 3）。
//!
//! # 语义契约
//!
//! - **宿主侧 NDJSON 成帧**：每条消息一行 JSON 对象（UTF-8）；对端连上后**先发**
//!   自己的 [`Handshake`] 一行（席位 = 对端声明），宿主收下后先查**席位边界**
//!   （`slot < seats`，越界拒连）+ [`protocol::verify_handshake`] 同口径校验元数据
//!   九字段（角色只收 `Player`；席位越界/撞号/角色或元数据不符**中止**——拒连，
//!   不入挂载），再回一行己方握手（同席位）供对端校验。
//!   与 bot 侧 `bot_sdk::connect`（先发后收）与「先发后收」的第三方实现
//!   （如 Python 示例）同构——双方都发先收，全双工互不阻塞。
//! - **每 tick 顺序**（[`crate::host::run_headless`] 同源）：注入逻辑时钟
//!   （`t * tick_len`，引擎绝不读墙钟）→ 收令 [`crate::engine::Engine::submit`]
//!   入队（N = 1，下一 `step()` 生效；丢弃类 TooLate/OverCap/DuplicateSeq
//!   不中止——引擎已记空操作）→ `step()` → 逐席位推帧（[`Engine::observation`]
//!   过滤管线 → [`Engine::push_observation`]，满则丢新帧）→ 日志落盘。
//!   开局先推 **tick-0 首帧**（与 [`crate::host::run_headless`] 对齐，Bot 不必晚一 tick）。
//! - **越权 = 协议违规**：`WrongRole` 由宿主处置——**踢掉该席位**
//!   （[`Engine::mark_disconnected`]，终局按 `disconnect` 裁决），世界照常推进。
//!   与 [`run_headless`] 把 `WrongRole` 当装配错误中止的口径不同：TCP 对端
//!   不可信（设计「Err 即违规信号，由宿主处置（计违规/断连）」）。
//! - **不可信对端加固（最小面）**：握手行读超时 [`HANDSHAKE_READ_TIMEOUT`]、
//!   指令行读超时 [`COMMAND_READ_TIMEOUT`]、单行长度上限 [`MAX_LINE_BYTES`]
//!   （防无界 `read_line` 内存攻击）；任一违规 = 拒连/断开该席位（不中止宿主）。
//!   重复 slot 声明**拒该连接并继续等待**，不中止整个宿主。
//! - **席位离场**：socket EOF / 线格式违规 / 读超时 → [`Engine::mark_disconnected`]——
//!   Bot 崩溃/断开**不拖死引擎**（已知债务红线），终局按 `disconnect` 裁决。
//! - **推帧 = 宿主侧有界发送缓冲**：帧入席位 [`crate::session::ObsQueue`]（容量
//!   [`crate::session::OBS_QUEUE_CAP`]，满则丢**新**帧），每席位一个**发送线程**
//!   出队写 socket（慢消费者丢帧、tick 不等——设计「帧可丢、tick 不能等」）。
//!   终局时**强制推送终局帧**（[`Engine::push_final_observation`]：淘汰最旧帧），
//!   客户端可显示 `EndState`，不必只看到 CONNECTION CLOSED。
//! - **关闭序（半开对端不挂死宿主）**：推终局帧 → 对已 `kicked`/`Closed`/
//!   写失败席位 `shutdown` → `join` 发送线程（[`WRITE_TIMEOUT`] 写超时保底：
//!   对端不读则丢弃该帧、标记写失败并返回）→ `shutdown` 剩余 socket / join
//!   读线程 → 关监听（函数返回）。**对端冻结/不读不会挂死宿主**，终局帧对
//!   正常对端仍是尽力投递（冻结对端允许收不到）。
//! - **节拍**：`realtime` = 按墙钟 `tick_hz` 推进（逻辑时钟仍是 `t * tick_len`）；
//!   缺省快跑不限速（验收/CI 用）。终局（[`Engine::end_state`]）即提前收束。
//! - 无真实 socket 的单测/集成测试仍走 [`crate::host::run_headless`] /
//!   `bot_sdk::connect_memory`（规约硬规则：集成测试不起真实 TCP）——本模块的
//!   验证 = 手动验收（真实进程对局）。

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use protocol::{
    verify_handshake, Handshake, PlayerCommand, PlayerId, Role, COORD_SCALE, HP_SCALE, MONEY_SCALE,
};

use crate::engine::{Engine, EngineConfig};
use crate::host::{game_meta, HostError, RunSummary, ENGINE_VERSION};
use crate::intake::SubmitError;
use crate::log::CommandLog;
use crate::ruleset::Ruleset;
use crate::session::Session;

/// 握手行读超时（未认证对端不可信；超时即拒连，不拖住 accept 循环）。
pub const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// 指令行读超时：对局内 Bot 可长时间不发指令（官方推进刷新 400 tick = 20s
/// @20Hz）——30s 留足余量；超时视为对端失联/半开连接，断开该席位。
pub const COMMAND_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// 写超时（握手回执 + 全部观察帧）：对端不读则 `writeln!/flush` 最多阻塞 2s
/// 即报错——发送线程**丢弃该帧、标记该席位写失败并返回**，绝不重试阻塞；
/// 宿主 join 发送线程因此不会因冻结对端而永久挂死（设计红线：Bot 崩溃/断开
/// 不得拖死引擎）。冻结对端允许收不到终局帧（终局帧只对正常对端尽力投递）。
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// 单行长度上限（握手/指令 NDJSON 行）：防无界 `read_line` 内存攻击。
/// 64 KiB 对合法消息（实体观察行最长，实体会被过滤到可见集）远够。
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// 读线程 → 主循环的席位事件。
enum SeatEvent {
    /// 该席位一条指令（线格式合法；归属/角色校验走 `Engine::submit`）。
    Cmd(PlayerId, PlayerCommand),
    /// 该席位离场（EOF / 线格式违规 / 读错误）。
    Closed(PlayerId),
}

/// 一个 TCP 席位的宿主侧句柄（保活 socket 用于收尾 shutdown）。
struct Seat {
    session: Session,
    stream: TcpStream,
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
}

/// 收尾时需要先 `shutdown` 的席位：已踢（越权）/已离场（EOF、读超时、线格式
/// 违规）/发送线程写失败（对端不读、写超时）三者并集，`PlayerId` 升序。
///
/// 纯函数便于单测（不依赖真实 socket）：先 shutdown 死席位再 join 发送线程，
/// 保证冻结对端不会让 `join` 永久阻塞。
fn seats_to_shutdown(
    kicked: &BTreeSet<PlayerId>,
    write_failed: &BTreeSet<PlayerId>,
) -> Vec<PlayerId> {
    kicked.union(write_failed).copied().collect()
}

/// TCP 宿主运行一局：`seats` 个参赛席位（**席位号 = 对端握手声明**，撞号/越界拒连）
/// 全部连上且握手通过后开局，逐 tick 推进至终局或 `ticks` 上限；日志写
/// `log_path`（[`game_meta`] 真哈希口径，同 [`crate::host::run_headless`]）。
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
    map: crate::map::MapData,
    rules: Ruleset,
) -> Result<RunSummary, HostError> {
    let mut engine = Engine::new(cfg, seed, map.clone(), rules.clone()).map_err(HostError::Init)?;
    let meta = game_meta(seed, &cfg, &map, &rules);
    let mut log = CommandLog::create(log_path, &meta).map_err(HostError::Io)?;
    let initial_ore: u64 = map.ore.iter().map(|&v| u64::from(v)).sum();

    let listener = TcpListener::bind(listen).map_err(HostError::Io)?;
    let (evt_tx, evt_rx) = mpsc::channel::<SeatEvent>();
    let shutdown = Arc::new(AtomicBool::new(false));
    // 写失败席位（发送线程写超时/错误时登记；收尾 join 前据此 shutdown）。
    let write_failed: Arc<Mutex<BTreeSet<PlayerId>>> = Arc::new(Mutex::new(BTreeSet::new()));

    // 连接 + 握手（席位 = 对端声明；握手元数据 = 宿主权威口径）。
    // 不可信对端：握手失败/超时/重复 slot 一律**拒该连接并继续等待**，
    // 绝不中止整个宿主（只影响违规连接）。
    let mut seat_v: Vec<Seat> = Vec::new();
    while (seat_v.len() as u8) < seats {
        let (stream, peer) = listener.accept().map_err(HostError::Io)?;
        // 写超时覆盖握手回执与后续全部观察帧（对端不读 → 2s 内报错返回）。
        if let Err(e) = stream.set_write_timeout(Some(WRITE_TIMEOUT)) {
            println!("[host] 拒绝连接 {peer}: 设置写超时失败: {e}");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        if let Err(e) = stream.set_read_timeout(Some(HANDSHAKE_READ_TIMEOUT)) {
            println!("[host] 拒绝连接 {peer}: 设置握手读超时失败: {e}");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let mut reader = match stream.try_clone() {
            Ok(s) => BufReader::new(s),
            Err(e) => {
                println!("[host] 拒绝连接 {peer}: 复制读句柄失败: {e}");
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
        };
        let session = match read_client_handshake(&mut reader, seats, &map, &rules) {
            Ok(s) => s,
            Err(e) => {
                println!("[host] 拒绝连接 {peer}: {e}");
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
        };
        let slot = session.slot;
        if seat_v.iter().any(|s| s.session.slot == slot) {
            println!("[host] 拒绝连接 {peer}: 席位 {slot} 重复声明（该席位已在座）");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        // 指令行读超时（比握手宽松：合法 Bot 可长时间不发指令）。
        if let Err(e) = stream.set_read_timeout(Some(COMMAND_READ_TIMEOUT)) {
            println!("[host] 拒绝连接 {peer}: 设置指令读超时失败: {e}");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let hs = Handshake {
            engine_version: ENGINE_VERSION.to_string(),
            ruleset_hash: rules.hash(),
            map_hash: map.hash(),
            coord_scale: COORD_SCALE as u32,
            hp_scale: HP_SCALE as u32,
            money_scale: MONEY_SCALE as u32,
            tick_hz: rules.tick_hz,
            slot,
            role: Role::Player,
        };
        if let Err(e) = reply_handshake(&stream, &hs) {
            println!("[host] 拒绝连接 {peer}: 回握手失败: {e}");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        engine.attach_session(session.clone());
        let reader_h = spawn_reader(reader, slot, evt_tx.clone(), shutdown.clone());
        let writer = spawn_writer(
            stream.try_clone().map_err(HostError::Io)?,
            session.clone(),
            shutdown.clone(),
            write_failed.clone(),
        );
        println!("[host] 席位 {slot} 已连接（{peer}）握手通过");
        seat_v.push(Seat { session, stream, writer: Some(writer), reader: Some(reader_h) });
    }
    drop(evt_tx); // 主循环只收读线程的副本；读线程全退 = 通道关闭。

    // 开局首帧（tick-0 状态；与 run_headless 对齐，Bot 不必晚一 tick）。
    for seat in &seat_v {
        let obs = engine.observation(seat.session.slot, seat.session.role.clone());
        engine.push_observation(&seat.session.obs_queue, obs);
    }

    let tick_len_ms = 1000 / u64::from(cfg.tick_hz);
    let mut hashes = Vec::with_capacity(ticks as usize);
    let mut kicked: BTreeSet<PlayerId> = BTreeSet::new();
    let start = Instant::now();
    let mut ran: u64 = 0;

    for t in 0..ticks {
        engine.inject_now(t * tick_len_ms);
        // 收令（读线程 → 通道）→ submit 入队（N = 1，下一 step 生效）。
        while let Ok(evt) = evt_rx.try_recv() {
            match evt {
                SeatEvent::Cmd(slot, cmd) => {
                    if kicked.contains(&slot) {
                        continue;
                    }
                    let Some(seat) = seat_v.iter().find(|s| s.session.slot == slot) else {
                        continue;
                    };
                    match engine.submit(&seat.session, cmd) {
                        Ok(())
                        | Err(
                            SubmitError::TooLate
                            | SubmitError::OverCap
                            | SubmitError::DuplicateSeq,
                        ) => {}
                        // 越权 = 协议违规：踢席位（disconnected 败因随终局裁决）。
                        Err(SubmitError::WrongRole) => {
                            println!("[host] 席位 {slot} 越权提交，断开该席位");
                            kicked.insert(slot);
                            engine.mark_disconnected(slot);
                            let _ = seat.stream.shutdown(Shutdown::Both);
                        }
                    }
                }
                SeatEvent::Closed(slot) => {
                    if kicked.insert(slot) {
                        println!("[host] 席位 {slot} 离场（EOF/线格式违规）");
                        engine.mark_disconnected(slot);
                    }
                }
            }
        }
        engine.step();
        // 推帧（宿主生产者口径；踢掉的席位不再收帧）。
        for seat in &seat_v {
            if kicked.contains(&seat.session.slot) {
                continue;
            }
            let obs = engine.observation(seat.session.slot, seat.session.role.clone());
            engine.push_observation(&seat.session.obs_queue, obs);
        }
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).map_err(HostError::Io)?;
        hashes.push(engine.state_hash());
        ran = t + 1;

        if engine.end_state().is_some() {
            break;
        }
        if realtime {
            let target = start + Duration::from_millis((t + 1) * tick_len_ms);
            let now = Instant::now();
            if target > now {
                thread::sleep(target - now);
            }
        }
        if (t + 1) % 200 == 0 {
            println!("[host] tick {}…", t + 1);
        }
    }

    // 终局帧：最后一条观察携带 `EndState`，强制入队（淘汰最旧帧，不被背压丢弃）；
    // 发送线程在 shutdown 后仍会把队列排空再退出（见 `spawn_writer`）。
    if engine.end_state().is_some() {
        for seat in &seat_v {
            if kicked.contains(&seat.session.slot) {
                continue;
            }
            let obs = engine.observation(seat.session.slot, seat.session.role.clone());
            engine.push_final_observation(&seat.session.obs_queue, obs);
        }
    }

    // 收尾（半开对端不挂死）：终局帧已强制入队 → 先对已踢/已离场/写失败席位
    // shutdown（唤醒可能阻塞在 write 的发送线程）→ 通知发送线程排空退出 → join；
    // 写超时 [`WRITE_TIMEOUT`] 是冻结对端的保底（join 最多多等一个写超时）。
    shutdown.store(true, Ordering::SeqCst);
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
    let remaining_ore: u64 =
        engine.world().map.ore_amounts.values().map(|&v| u64::from(v)).sum();
    println!(
        "[host] 矿量: 初始 {initial_ore} 剩余 {remaining_ore}（默认不再生，成功标准 7）"
    );
    Ok(RunSummary {
        ticks: ran,
        hashes,
        meta,
        end_state: engine.end_state().cloned(),
    })
}

/// 握手（宿主侧）：收对端一行握手（**席位 = 对端声明**）→
/// [`validate_client_handshake`] 校验（席位边界 + 角色 + 元数据九字段）→
/// 通过则返回该席位的 [`Session`]（调用方随后 [`reply_handshake`] 回己方一行
/// 并 `attach_session`——**校验失败即拒连：连接随手关闭、不入 sessions**）。
fn read_client_handshake(
    reader: &mut BufReader<TcpStream>,
    seats: u8,
    map: &crate::map::MapData,
    rules: &Ruleset,
) -> Result<Session, HostError> {
    let line = read_line_limited(reader, MAX_LINE_BYTES)
        .map_err(|e| HostError::Wire(format!("握手读失败（超时/超长/IO）: {e}")))?
        .ok_or_else(|| HostError::Wire("对端未发握手即关闭".to_string()))?;
    let remote: Handshake = serde_json::from_str(line.trim_end_matches(['\n', '\r']))
        .map_err(|e| HostError::Wire(format!("握手解析失败: {e}")))?;
    validate_client_handshake(&remote, seats, map, rules)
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
            let available = reader.fill_buf()?;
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
/// 1. 角色只收 [`Role::Player`]（旁观握手拒连）；
/// 2. **席位边界**：对端声明 `slot` 必须 `< seats`——越界直接拒连（否则会以
///    `Session::bot_player(slot)` 挂成幽灵席位）；
/// 3. 元数据九字段按 [`protocol::verify_handshake`] 同口径逐字段比对（构造同
///    席位期望值复用比对，任一不符即拒）。
///
/// 通过才构造 [`Session`]（调用方拿到它之后才 `attach_session`）。越界/角色用
/// [`HostError::Wire`]（显式报出声明值与合法区间；[`protocol::HandshakeError`]
/// 无越界变体，且协议 crate 的口径不因宿主专属边界而扩张），元数据不符用
/// [`HostError::Handshake`]（与 [`protocol::verify_handshake`] 的拒因同源）。
fn validate_client_handshake(
    remote: &Handshake,
    seats: u8,
    map: &crate::map::MapData,
    rules: &Ruleset,
) -> Result<Session, HostError> {
    if remote.role != Role::Player {
        return Err(HostError::Wire(format!("角色不符（只收 Player）: {:?}", remote.role)));
    }
    if remote.slot >= seats {
        return Err(HostError::Wire(format!(
            "席位越界拒连：对端声明 slot {}，合法席位 0..{}（seats = {seats}）",
            remote.slot,
            seats.saturating_sub(1)
        )));
    }
    // 元数据校验 = verify_handshake 同口径（slot/role 由构造点定死后逐字段比对）。
    let expected = Handshake {
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        coord_scale: COORD_SCALE as u32,
        hp_scale: HP_SCALE as u32,
        money_scale: MONEY_SCALE as u32,
        tick_hz: rules.tick_hz,
        slot: remote.slot,
        role: Role::Player,
    };
    verify_handshake(&expected, remote).map_err(HostError::Handshake)?;
    Ok(Session::bot_player(remote.slot))
}

/// 握手（宿主侧）：回己方一行（同席位），供对端 [`protocol::verify_handshake`]。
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
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut w = stream;
        loop {
            let mut drained = 0usize;
            while let Some(obs) = session.obs_queue.pop() {
                let Ok(line) = serde_json::to_string(&obs) else { continue };
                if writeln!(w, "{line}").is_err() || w.flush().is_err() {
                    // 写超时/错误 = 对端不读/已断开：丢弃该帧、标记写失败并返回。
                    // 绝不重试阻塞——宿主收尾据此 shutdown + join，不挂死引擎。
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

/// 每席位读线程：socket 行 → [`PlayerCommand`] → 主循环通道。EOF / 线格式违规 /
/// 读超时 / 行超长 → [`SeatEvent::Closed`]（宿主 `mark_disconnected`，不拖死引擎）。
/// 接手握手阶段的同一个 [`BufReader`]（缓冲字节不丢）。
fn spawn_reader(
    mut r: BufReader<TcpStream>,
    slot: PlayerId,
    tx: Sender<SeatEvent>,
    shutdown: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || loop {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        match read_line_limited(&mut r, MAX_LINE_BYTES) {
            Ok(Some(line)) => {
                let parsed: Result<PlayerCommand, _> =
                    serde_json::from_str(line.trim_end_matches(['\n', '\r']));
                match parsed {
                    Ok(cmd) => {
                        if tx.send(SeatEvent::Cmd(slot, cmd)).is_err() {
                            return;
                        }
                    }
                    // 线格式违规 = 不可信对端：断开处置（同 EOF）。
                    Err(_) => {
                        let _ = tx.send(SeatEvent::Closed(slot));
                        return;
                    }
                }
            }
            // EOF / 读超时 / 行超长（均按对端失联/违规断开该席位）。
            Ok(None) | Err(_) => {
                let _ = tx.send(SeatEvent::Closed(slot));
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{m0_map, m0_rules};
    use protocol::HandshakeError;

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
            slot,
            role: Role::Player,
        }
    }

    /// 席位边界：对端声明 `slot >= seats` 一律拒连（否则会挂成幽灵席位），
    /// 错误信息须点明声明值与合法区间。
    #[test]
    fn test_declared_slot_beyond_seats_is_rejected() {
        let map = m0_map();
        let rules = m0_rules();
        for slot in [2u8, 3, 255] {
            let err = validate_client_handshake(&valid_handshake(slot), 2, &map, &rules)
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
        assert!(validate_client_handshake(&valid_handshake(1), 1, &map, &rules).is_err());
    }

    /// 合法区间（0..seats）放行，返回同席位 Player 会话（边界 seats-1 不误拒）。
    #[test]
    fn test_slot_within_seats_is_accepted() {
        let map = m0_map();
        let rules = m0_rules();
        for slot in [0u8, 1] {
            let session = validate_client_handshake(&valid_handshake(slot), 2, &map, &rules)
                .expect("区间内席位应通过");
            assert_eq!(session.slot, slot);
            assert_eq!(session.role, Role::Player);
        }
    }

    /// 元数据仍按 `verify_handshake` 同口径拒连（抽取纯函数后不放宽）。
    #[test]
    fn test_metadata_mismatch_is_rejected() {
        let map = m0_map();
        let rules = m0_rules();
        let mut hs = valid_handshake(0);
        hs.map_hash = "map-OLD".to_string();
        assert!(matches!(
            validate_client_handshake(&hs, 2, &map, &rules),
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

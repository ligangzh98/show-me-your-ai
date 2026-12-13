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
//! - **越权 = 协议违规**：`WrongRole` 由宿主处置——**踢掉该席位**
//!   （[`Engine::mark_disconnected`]，终局按 `disconnect` 裁决），世界照常推进。
//!   与 [`run_headless`] 把 `WrongRole` 当装配错误中止的口径不同：TCP 对端
//!   不可信（设计「Err 即违规信号，由宿主处置（计违规/断连）」）。
//! - **席位离场**：socket EOF / 线格式违规 → [`Engine::mark_disconnected`]——
//!   Bot 崩溃/断开**不拖死引擎**（已知债务红线），终局按 `disconnect` 裁决。
//! - **推帧 = 宿主侧有界发送缓冲**：帧入席位 [`crate::session::ObsQueue`]（容量
//!   [`crate::session::OBS_QUEUE_CAP`]，满则丢**新**帧），每席位一个**发送线程**
//!   出队写 socket（慢消费者丢帧、tick 不等——设计「帧可丢、tick 不能等」）。
//! - **节拍**：`realtime` = 按墙钟 `tick_hz` 推进（逻辑时钟仍是 `t * tick_len`）；
//!   缺省快跑不限速（验收/CI 用）。终局（[`Engine::end_state`]）即提前收束。
//! - 无真实 socket 的单测/集成测试仍走 [`crate::host::run_headless`] /
//!   `bot_sdk::connect_memory`（规约硬规则：集成测试不起真实 TCP）——本模块的
//!   验证 = 手动验收（真实进程对局）。

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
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

    let listener = TcpListener::bind(listen).map_err(HostError::Io)?;
    let (evt_tx, evt_rx) = mpsc::channel::<SeatEvent>();
    let shutdown = Arc::new(AtomicBool::new(false));

    // 连接 + 握手（席位 = 对端声明；握手元数据 = 宿主权威口径）。
    let mut seat_v: Vec<Seat> = Vec::new();
    for _ in 0..seats {
        let (stream, peer) = listener.accept().map_err(HostError::Io)?;
        let mut reader = BufReader::new(stream.try_clone().map_err(HostError::Io)?);
        let session = read_client_handshake(&mut reader, seats, &map, &rules)?;
        let slot = session.slot;
        if seat_v.iter().any(|s| s.session.slot == slot) {
            return Err(HostError::Wire(format!("席位 {slot} 重复声明（对端 {peer}）")));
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
        reply_handshake(&stream, &hs)?;
        engine.attach_session(session.clone());
        let reader_h = spawn_reader(reader, slot, evt_tx.clone(), shutdown.clone());
        let writer = spawn_writer(stream.try_clone().map_err(HostError::Io)?, session.clone(), shutdown.clone());
        println!("[host] 席位 {slot} 已连接（{peer}）握手通过");
        seat_v.push(Seat { session, stream, writer: Some(writer), reader: Some(reader_h) });
    }
    drop(evt_tx); // 主循环只收读线程的副本；读线程全退 = 通道关闭。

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

    // 收尾：停线程（shutdown 解除阻塞读），join 不留僵尸。
    shutdown.store(true, Ordering::SeqCst);
    for mut seat in seat_v {
        let _ = seat.stream.shutdown(Shutdown::Both);
        if let Some(h) = seat.writer.take() {
            let _ = h.join();
        }
        if let Some(h) = seat.reader.take() {
            let _ = h.join();
        }
    }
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
    let mut line = String::new();
    if reader.read_line(&mut line).map_err(HostError::Io)? == 0 {
        return Err(HostError::Wire("对端未发握手即关闭".to_string()));
    }
    let remote: Handshake = serde_json::from_str(line.trim_end_matches(['\n', '\r']))
        .map_err(|e| HostError::Wire(format!("握手解析失败: {e}")))?;
    validate_client_handshake(&remote, seats, map, rules)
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
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut w = stream;
        while !shutdown.load(Ordering::SeqCst) {
            let mut drained = 0usize;
            while let Some(obs) = session.obs_queue.pop() {
                let Ok(line) = serde_json::to_string(&obs) else { continue };
                if writeln!(w, "{line}").is_err() || w.flush().is_err() {
                    return;
                }
                drained += 1;
            }
            if drained == 0 {
                thread::sleep(Duration::from_millis(1));
            }
        }
    })
}

/// 每席位读线程：socket 行 → [`PlayerCommand`] → 主循环通道。EOF / 线格式违规
/// → [`SeatEvent::Closed`]（宿主 `mark_disconnected`，不拖死引擎）。
/// 接手握手阶段的同一个 [`BufReader`]（缓冲字节不丢）。
fn spawn_reader(
    mut r: BufReader<TcpStream>,
    slot: PlayerId,
    tx: Sender<SeatEvent>,
    shutdown: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        loop {
            if shutdown.load(Ordering::SeqCst) {
                return;
            }
            let mut line = String::new();
            match r.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(SeatEvent::Closed(slot));
                    return;
                }
                Ok(_) => {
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
}

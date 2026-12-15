//! 无头宿主装配：引擎 + 席位会话 + 内存 Bot + tick 循环 + 指令日志（M0/M1 验收路径）。
//!
//! # 语义契约
//!
//! - **纯装配函数**[`run_headless`]：二进制只做参数解析（[`crate`]
//!   `src/bin/headless.rs`），测试测装配函数、不测进程。缺省 `--map` 跑
//!   **空地图/空规则**（[`m0_map`] / [`m0_rules`]，M0 兼容）；`--map <path>` 经
//!   [`load_data`] 装载真地图 + 阵营数据表（Task 13 接管真哈希，见下）。
//! - **每 tick 顺序**：注入逻辑时钟（`t * tick_len_ms`，引擎绝不读墙钟）→
//!   每席位「**出队观察帧**（席位 [`crate::session::ObsQueue`]，背压丢帧 =
//!   该 tick 无观察）→ bot 出指令 → [`Engine::submit`] 入队」（N = 1，下一
//!   `step()` 应用阶段生效）→ `step()` → **推新帧**（`push_frame`：
//!   `build_observation` → `push_observation`，满则丢新帧、模拟永不阻塞）→
//!   账本 [`CommandLog::append_tick`] 落盘 → 记录状态哈希。
//! - **观察交付 = 宿主侧有界发送缓冲**（[`crate::session::ObsQueue`]，每席位一
//!   队列挂会话侧）：宿主是生产者（开局首帧 + 每 tick `step()` 后推帧），消费方
//!   出队（本宿主 bot 循环 / 内存连接 `recv_obs` / 未来 TCP 宿主发送线程）；
//!   帧可丢、tick 不能等。帧内容为**过滤后真帧**（[`Engine::observation`]，
//!   Task 18 过滤管线：参赛走同一过滤 API + 己方经济；旁观 = 角色权限上帝全图
//!   + 全部经济），替换 Task 7 的 M0 占位帧。
//! - **提交失败处置**：丢弃类（TooLate/OverCap/DuplicateSeq）不中止——引擎已
//!   记空操作进权威日志（丢弃集合确定性由 [`crate::intake`] 保证）；
//!   [`SubmitError::WrongRole`] = 协议违规（装配错误），立即
//!   [`HostError::BotViolation`] 中止。
//! - **日志头元数据走真哈希**：[`run_headless`] 的 `ruleset_hash`/`map_hash` 取
//!   [`Ruleset::hash`] / [`MapData::hash`]（Task 13 `--map` 接管真哈希）；
//!   [`m0_meta`] 也用 empty-map 真哈希（M0 夹具/回放门禁同口径）。

use std::fmt;
use std::path::Path;

use protocol::{Observation, PlayerCommand, PlayerId};

use crate::engine::{Engine, EngineConfig, InitError};
use crate::intake::SubmitError;
use crate::log::{CommandLog, LogError, LogMeta};
use crate::map::{MapData, MapError};
use crate::ruleset::{Ruleset, RulesetError};
use crate::session::Session;
use crate::teams::TeamAssignment;

/// 引擎版本（握手与日志头 `engine_version` 同一口径）。
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
/// M0 占位地图哈希（历史握手夹具口径；`m0_meta` 已改真哈希，
/// `run_headless`/`run_tcp_host` 一律 [`MapData::hash`]）。
pub const M0_MAP_HASH: &str = "map-empty";

/// M0 空地图（缺省 `--map`，M0 兼容）：1×1 可走可建、无矿、无初始实体。
/// 最小自洽 [`MapData`]（[`crate::map::validate_map`] 口径下合法的「空图」）。
pub fn m0_map() -> MapData {
    MapData {
        w: 1,
        h: 1,
        walk: vec![1],
        build: vec![1],
        ore: vec![0],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    }
}

/// M0 空规则集（M0 跑空规则）。
pub fn m0_rules() -> Ruleset {
    Ruleset::default()
}

/// M0 空规则集的 `ruleset_hash`（[`Ruleset::hash`]，含数值换算常量）——
/// 握手/日志头口径；与 [`m0_rules`] 构造的引擎同源。
pub fn m0_ruleset_hash() -> String {
    m0_rules().hash()
}

/// M0 日志头部元数据（seed + **empty-map 真哈希** + 真规则集哈希 + 协议换算口径）。
/// `unit_table_version` = [`crate::log::UNIT_TABLE_VERSION`]（HP/资金/坐标换算契约
/// 版本）、`log_format` = [`crate::log::LOG_FORMAT`]（日志格式版本门禁）。
/// 真地图对局用 [`run_headless`] 内建的真哈希口径（[`MapData::hash`]）。
pub fn m0_meta(seed: u64, cfg: &EngineConfig) -> LogMeta {
    LogMeta {
        seed,
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: m0_ruleset_hash(),
        map_hash: m0_map().hash(),
        tick_hz: cfg.tick_hz,
        coord_scale: protocol::COORD_SCALE as u32,
        unit_table_version: crate::log::UNIT_TABLE_VERSION,
        teams: Vec::new(),
        log_format: crate::log::LOG_FORMAT,
    }
}

/// 对局日志头元数据（**真哈希**口径）：`ruleset_hash` = [`Ruleset::hash`]、
/// `map_hash` = [`MapData::hash`]；`log_format` = [`crate::log::LOG_FORMAT`]。
pub fn game_meta(
    seed: u64,
    cfg: &EngineConfig,
    map: &MapData,
    rules: &Ruleset,
    teams: &TeamAssignment,
) -> LogMeta {
    LogMeta {
        seed,
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: rules.hash(),
        map_hash: map.hash(),
        tick_hz: cfg.tick_hz,
        coord_scale: protocol::COORD_SCALE as u32,
        unit_table_version: crate::log::UNIT_TABLE_VERSION,
        teams: teams.as_slice().to_vec(),
        log_format: crate::log::LOG_FORMAT,
    }
}

/// `--map <path>` 数据装载（决议 4）：地图 TOML 在 `<path>`，阵营规则表取同数据根
/// `factions/first.toml`（`data/maps/duel_64.toml` → `data/factions/first.toml`）。
/// 只装载不校验——`validate_map` 在 [`Engine::new`] 装配时把关（失败拒绝开局）。
pub fn load_data(map_path: &Path) -> Result<(MapData, Ruleset), HostError> {
    let text = std::fs::read_to_string(map_path).map_err(HostError::Io)?;
    let map = MapData::from_toml(&text).map_err(HostError::Map)?;
    let root = map_path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| HostError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "地图路径缺数据根（期望 <root>/maps/<name>.toml）",
        )))?;
    let rules_path = root.join("factions").join("first.toml");
    let rules_text = std::fs::read_to_string(&rules_path).map_err(HostError::Io)?;
    let rules = Ruleset::from_toml(&rules_text).map_err(HostError::Rules)?;
    Ok((map, rules))
}

/// 内存 Bot 大脑（无头宿主每 tick 驱动一次）：观察 → 可选指令。
/// bot_sdk 的 `EchoBot` 实现之；测试可自带实现。**不实现 AI**——示例只走通
/// 「收观察→发指令→进日志」链路。
pub trait HeadlessBot {
    /// 收一帧观察，返回本 tick 要提交的指令（`None` = 弃权）。
    fn on_observation(&mut self, obs: &Observation) -> Option<PlayerCommand>;
}

/// 无头宿主运行失败。
#[derive(Debug)]
pub enum HostError {
    /// 引擎构造失败（配置非法 / 地图校验失败拒绝开局）。
    Init(InitError),
    /// 指令日志读写/追加失败。
    Log(LogError),
    /// 文件系统层错误。
    Io(std::io::Error),
    /// 地图数据表解析/校验失败（[`MapData::from_toml`]）。
    Map(MapError),
    /// 阵营规则表解析失败（[`Ruleset::from_toml`]）。
    Rules(RulesetError),
    /// Bot 越权提交（`WrongRole`）：宿主会话装配错误，立即中止。
    BotViolation(PlayerId),
    /// TCP 宿主握手拒连（[`protocol::verify_handshake`] 逐字段校验不符）。
    Handshake(protocol::HandshakeError),
    /// TCP 宿主线格式/席位违规（握手行缺失/非法 JSON/读超时/行超长/
    /// 席位越界/席位撞号/旁观席位数非法/**等待参赛席位连接超时**——
    /// 不可信对端一律拒连或断开该席位；期限超时中止开局并列出未连上席位）。
    Wire(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::Init(e) => write!(f, "引擎构造失败: {e}"),
            HostError::Log(e) => write!(f, "指令日志失败: {e}"),
            HostError::Io(e) => write!(f, "I/O 错误: {e}"),
            HostError::Map(e) => write!(f, "地图数据表失败: {e}"),
            HostError::Rules(e) => write!(f, "阵营规则表失败: {e}"),
            HostError::BotViolation(slot) => write!(f, "席位 {slot} 越权提交（协议违规），中止运行"),
            HostError::Handshake(e) => write!(f, "{e}"),
            HostError::Wire(what) => write!(f, "TCP 线格式/席位违规: {what}"),
        }
    }
}

impl std::error::Error for HostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HostError::Init(e) => Some(e),
            HostError::Log(e) => Some(e),
            HostError::Io(e) => Some(e),
            HostError::Map(e) => Some(e),
            HostError::Rules(e) => Some(e),
            HostError::Handshake(e) => Some(e),
            HostError::BotViolation(_) | HostError::Wire(_) => None,
        }
    }
}

/// 一局无头对局的运行摘要（终局裁决 [`Engine::end_state`] 的快照随摘要返回：
/// `None` = 对局跑完 `ticks` 个 tick 仍未终局）。
#[derive(Clone, Debug)]
pub struct RunSummary {
    /// 实际跑过的 tick 数（终局提前收束时 < `ticks` 上限）。
    pub ticks: u64,
    /// 逐 tick 权威状态哈希（每 tick `step()` 后），供回放逐 tick 比对。
    pub hashes: Vec<[u8; 32]>,
    /// 落盘日志的头部元数据（`CommandLog::open` 的期望口径）。
    pub meta: LogMeta,
    /// 终局裁决（③ 唯一评估点产物；[`crate::verdict`]——席位败因齐套裁决 /
    /// 软超时计分，`None` = 未终局）。
    pub end_state: Option<crate::EndState>,
    /// 每 tick 主体耗时统计（TCP 宿主；`None` = 无头宿主未采样）。
    pub step: Option<StepStats>,
}

/// 每 tick 主体耗时（step + 推帧 + 日志 + 哈希），毫秒；性能闸门用。
#[derive(Clone, Copy, Debug, Default)]
pub struct StepStats {
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

/// 观察生产帧（观察管线唯一交付路径）：[`Engine::observation`]（Task 18 过滤
/// 管线）→ [`Engine::push_observation`] 入该席位 [`crate::session::ObsQueue`]
/// （宿主侧有界发送缓冲；满则丢**新**帧返回 false、模拟永不阻塞——Task 6 语义
/// 不变）。消费方：内存连接 `recv_obs`（bot_sdk）/ 本宿主 bot 循环 / 未来 TCP
/// 宿主发送线程。
fn push_frame(engine: &Engine, session: &Session) -> bool {
    let obs = engine.observation(session.slot, session.role.clone());
    engine.push_observation(&session.obs_queue, obs)
}

/// 终局帧（宿主收尾专用）：满则淘汰最旧帧，`EndState` 不被背压丢弃。
fn push_final_frame(engine: &Engine, session: &Session) {
    let obs = engine.observation(session.slot, session.role.clone());
    engine.push_final_observation(&session.obs_queue, obs);
}

/// 无头宿主装配（**纯函数**，M0/M1 验收路径）：构造引擎（`map`/`rules`——缺省
/// 传 [`m0_map`]/[`m0_rules`] 跑 M0 空图；`--map` 路径传 [`load_data`] 装载的
/// 真数据，`Engine::new` 内 `validate_map` 失败即拒绝开局）→ 挂载各 bot 席位会话
/// → 逐 tick「收观察 → 出指令 → 提交 → 步进 → 日志落盘」。`ticks` 个 tick 后
/// 返回 [`RunSummary`]（**终局即提前收束**，`ticks` = 实际跑过的 tick 数）；
/// 日志写入 `log_path`（同名截断重建），头元数据走 [`game_meta`] 真哈希口径。
/// 终局时额外把**终局帧**（携带 `EndState`）强制推入每席位队列（不被背压丢弃）。
pub fn run_headless(
    cfg: EngineConfig,
    seed: u64,
    ticks: u64,
    log_path: &Path,
    bots: Vec<(Session, Box<dyn HeadlessBot>)>,
    map: MapData,
    rules: Ruleset,
    teams: TeamAssignment,
) -> Result<RunSummary, HostError> {
    // PF6：宿主路径不保留整局账本（只留最后一条；全量由落盘日志承担）。
    let host_cfg = EngineConfig { keep_applied_log: false, ..cfg };
    let mut engine =
        Engine::new_with_teams(host_cfg, seed, map.clone(), rules.clone(), teams.clone())
            .map_err(HostError::Init)?;
    let meta = game_meta(seed, &cfg, &map, &rules, &teams);
    let mut log =
        CommandLog::create(log_path, &meta).map_err(|e| HostError::Log(LogError::Io(e)))?;

    let tick_len_ms = 1000 / u64::from(cfg.tick_hz);
    let mut seats = bots;
    for (session, _) in &seats {
        engine.attach_session(session.clone());
    }
    // 生产者：开局推首帧（tick 0 状态）——此后每 tick `step()` 后推帧（见下）。
    for (session, _) in &seats {
        let _ = push_frame(&engine, session);
    }

    let mut hashes = Vec::with_capacity(ticks as usize);
    for t in 0..ticks {
        // 逻辑时钟（宿主注入；引擎自身绝不读墙钟）：tick T 起点 = T * tick_len。
        engine.inject_now(t * tick_len_ms);
        // 消费者：从席位 [`ObsQueue`] 出队当 tick 观察帧（背压丢帧 = 该 tick 无
        // 观察，Bot 按「暂无帧」跳过一轮）→ bot 出指令 → 提交入队（N = 1）。
        for (session, brain) in seats.iter_mut() {
            let Some(obs) = session.obs_queue.pop() else {
                continue;
            };
            if let Some(cmd) = brain.on_observation(&obs) {
                match engine.submit(session, cmd) {
                    Ok(()) => {}
                    // 丢弃类：引擎已记空操作进权威日志（正常丢弃路径），不中止。
                    Err(SubmitError::TooLate | SubmitError::OverCap | SubmitError::DuplicateSeq) => {}
                    // 越权 = 协议违规（装配错误）：立即中止。
                    Err(SubmitError::WrongRole) => return Err(HostError::BotViolation(session.slot)),
                }
            }
        }
        engine.step();
        // 生产者：`step()` 后为每席位推新帧（满则丢新帧、模拟永不阻塞）。
        for (session, _) in &seats {
            let _ = push_frame(&engine, session);
        }
        let rec = engine.last_tick_record().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).map_err(|e| HostError::Log(LogError::Io(e)))?;
        hashes.push(engine.state_hash());
        // 终局即提前收束（与 TCP 宿主同口径；日志/哈希只记实际跑过的 tick）。
        if engine.end_state().is_some() {
            break;
        }
    }
    // PF7：终局/收尾必 flush（即使未满 20 tick 批量窗口）。
    log.flush().map_err(|e| HostError::Log(LogError::Io(e)))?;
    // 终局帧：最后一条观察携带 `EndState`（强制入队，避免背压丢帧）。
    if engine.end_state().is_some() {
        for (session, _) in &seats {
            push_final_frame(&engine, session);
        }
    }
    let ran = hashes.len() as u64;
    Ok(RunSummary {
        ticks: ran,
        hashes,
        meta,
        end_state: engine.end_state().cloned(),
        step: None,
    })
}

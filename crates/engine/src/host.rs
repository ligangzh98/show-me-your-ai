//! 无头宿主装配：引擎 + 席位会话 + 内存 Bot + tick 循环 + 指令日志（M0 验收路径）。
//!
//! # 语义契约
//!
//! - **纯装配函数**[`run_headless`]：二进制只做参数解析（[`crate`]
//!   `src/bin/headless.rs`），测试测装配函数、不测进程。M0 跑**空地图/空规则**
//!   （决议 1：`--map`/`--bots` 旗标 Task 13/22 再加）。
//! - **每 tick 顺序**：注入逻辑时钟（`t * tick_len_ms`，引擎绝不读墙钟）→
//!   每席位「收观察 → bot 出指令 → [`Engine::submit`] 入队」（N = 1，下一
//!   `step()` 应用阶段生效）→ `step()` → 账本 [`CommandLog::append_tick`] 落盘
//!   → 记录状态哈希。
//! - **观察为 M0 占位帧**（[`Observation{tick, you, entities: [], economy: 0}`]）：
//!   引擎侧暂无真观察源，Task 18 接过滤管线后换真帧。
//! - **提交失败处置**：丢弃类（TooLate/OverCap/DuplicateSeq）不中止——引擎已
//!   记空操作进权威日志（丢弃集合确定性由 [`crate::intake`] 保证）；
//!   [`SubmitError::WrongRole`] = 协议违规（装配错误），立即
//!   [`HostError::BotViolation`] 中止。
//! - **M0 占位元数据**：[`M0_MAP_HASH`] 为常量占位，Task 13 `--map` 接管真哈希；
//!   `ruleset_hash` 已走真哈希 [`m0_ruleset_hash`]（[`crate::ruleset::Ruleset::hash`]，
//!   含数值换算常量）。

use std::fmt;
use std::path::Path;

use protocol::{EconomySummary, Observation, PlayerCommand, PlayerId};

use crate::engine::{Engine, EngineConfig, InitError};
use crate::intake::SubmitError;
use crate::log::{CommandLog, LogError, LogMeta};
use crate::ruleset::Ruleset;
use crate::session::Session;
use crate::state::MapState;

/// 引擎版本（握手与日志头 `engine_version` 同一口径）。
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
/// M0 占位地图哈希（Task 13 `--map` 接管真哈希）。
pub const M0_MAP_HASH: &str = "map-empty";

/// M0 空地图（决议 1：`--map` Task 13 再加，M0 跑空地图）。
pub fn m0_map() -> MapState {
    MapState { cells: Vec::new(), ore_amounts: std::collections::BTreeMap::new() }
}

/// M0 空规则集（决议 1：M0 跑空规则）。
pub fn m0_rules() -> Ruleset {
    Ruleset::default()
}

/// M0 空规则集的 `ruleset_hash`（[`Ruleset::hash`]，含数值换算常量）——
/// 握手/日志头口径；与 [`m0_rules`] 构造的引擎同源。
pub fn m0_ruleset_hash() -> String {
    m0_rules().hash()
}

/// M0 日志头部元数据（seed + 空地图占位哈希 + 真规则集哈希 + 协议换算口径）。
/// `unit_table_version` 固定 1（HP/资金/坐标换算契约版本，见 [`crate::log`]）。
pub fn m0_meta(seed: u64, cfg: &EngineConfig) -> LogMeta {
    LogMeta {
        seed,
        engine_version: ENGINE_VERSION.to_string(),
        ruleset_hash: m0_ruleset_hash(),
        map_hash: M0_MAP_HASH.to_string(),
        tick_hz: cfg.tick_hz,
        coord_scale: protocol::COORD_SCALE as u32,
        unit_table_version: 1,
    }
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
    /// 引擎构造失败（配置非法）。
    Init(InitError),
    /// 指令日志读写/追加失败。
    Log(LogError),
    /// 文件系统层错误。
    Io(std::io::Error),
    /// Bot 越权提交（`WrongRole`）：宿主会话装配错误，立即中止。
    BotViolation(PlayerId),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::Init(e) => write!(f, "引擎构造失败: {e}"),
            HostError::Log(e) => write!(f, "指令日志失败: {e}"),
            HostError::Io(e) => write!(f, "I/O 错误: {e}"),
            HostError::BotViolation(slot) => write!(f, "席位 {slot} 越权提交（协议违规），中止运行"),
        }
    }
}

impl std::error::Error for HostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HostError::Init(e) => Some(e),
            HostError::Log(e) => Some(e),
            HostError::Io(e) => Some(e),
            HostError::BotViolation(_) => None,
        }
    }
}

/// 一局无头对局的运行摘要（终局裁决 Task 17 填充前无 `verdict`，M0 打印
/// `end_state: none`）。
#[derive(Clone, Debug)]
pub struct RunSummary {
    /// 实际跑过的 tick 数。
    pub ticks: u64,
    /// 逐 tick 权威状态哈希（每 tick `step()` 后），供回放逐 tick 比对。
    pub hashes: Vec<[u8; 32]>,
    /// 落盘日志的头部元数据（`CommandLog::open` 的期望口径）。
    pub meta: LogMeta,
}

/// 无头宿主装配（**纯函数**，M0 验收路径）：构造引擎（空地图/空规则）→
/// 挂载各 bot 席位会话 → 逐 tick「收观察 → 出指令 → 提交 → 步进 → 日志落盘」。
/// `ticks` 个 tick 后返回 [`RunSummary`]；日志写入 `log_path`（同名截断重建）。
pub fn run_headless(
    cfg: EngineConfig,
    seed: u64,
    ticks: u64,
    log_path: &Path,
    bots: Vec<(Session, Box<dyn HeadlessBot>)>,
) -> Result<RunSummary, HostError> {
    let mut engine = Engine::new(cfg, seed, m0_map(), m0_rules()).map_err(HostError::Init)?;
    let meta = m0_meta(seed, &cfg);
    let mut log = CommandLog::create(log_path, &meta).map_err(HostError::Io)?;

    let tick_len_ms = 1000 / u64::from(cfg.tick_hz);
    let mut seats = bots;
    for (session, _) in &seats {
        engine.attach_session(session.clone());
    }

    let mut hashes = Vec::with_capacity(ticks as usize);
    for t in 0..ticks {
        // 逻辑时钟（宿主注入；引擎自身绝不读墙钟）：tick T 起点 = T * tick_len。
        engine.inject_now(t * tick_len_ms);
        // 收观察（M0 占位帧）→ bot 出指令 → 提交入队（N = 1）。
        for (session, brain) in seats.iter_mut() {
            let obs = Observation {
                tick: t,
                you: session.slot,
                entities: Vec::new(),
                economy: EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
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
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).map_err(HostError::Io)?;
        hashes.push(engine.state_hash());
    }
    Ok(RunSummary { ticks, hashes, meta })
}

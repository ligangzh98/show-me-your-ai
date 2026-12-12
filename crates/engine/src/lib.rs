//! `engine` —— 权威确定性模拟（20 Hz tick、定点状态、指令日志、状态哈希）。
//!
//! 本 crate 建立权威世界状态（[`state`]）、确定性 RNG（[`rng`]）、状态哈希（[`hash`]）、
//! tick 循环 + 指令入队（[`engine`]、[`intake`]）、指令日志/回放（[`log`]）、
//! 会话边界（[`session`]：角色权限、角色宽限、观察背压）与无头宿主装配（[`host`]）。

pub mod engine;
pub mod hash;
pub mod host;
pub mod intake;
pub mod log;
pub mod rng;
pub mod session;
pub mod state;

pub use engine::{Engine, EngineConfig, InitError, Ruleset, TickRecord};
pub use hash::hash_state;
pub use host::{
    m0_map, m0_meta, m0_rules, run_headless, HeadlessBot, HostError, RunSummary, ENGINE_VERSION,
    M0_MAP_HASH, M0_RULESET_HASH,
};
pub use intake::{DropReason, NoOpRecord, SubmitError};
pub use log::{replay, CommandLog, LogError, LogMeta};
pub use protocol::*;
pub use rng::RngState;
pub use session::{ObsQueue, Session, BOT_PLAYER_GRACE_MS, HUMAN_PLAYER_GRACE_MS, OBS_QUEUE_CAP};
pub use state::{Entity, MapState, MoveIntegrator, PlayerState, WorldState};

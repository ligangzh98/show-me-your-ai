//! `engine` —— 权威确定性模拟（20 Hz tick、定点状态、指令日志、状态哈希）。
//!
//! 本 crate 建立权威世界状态（[`state`]）、确定性 RNG（[`rng`]）、状态哈希（[`hash`]）、
//! tick 循环 + 指令入队（[`engine`]、[`intake`]）与指令日志/回放（[`log`]）。

pub mod engine;
pub mod hash;
pub mod intake;
pub mod log;
pub mod rng;
pub mod state;

pub use engine::{Engine, EngineConfig, InitError, Ruleset, TickRecord};
pub use hash::hash_state;
pub use intake::{DropReason, NoOpRecord, SubmitError};
pub use log::{replay, CommandLog, LogError, LogMeta};
pub use protocol::*;
pub use rng::RngState;
pub use state::{Entity, MapState, MoveIntegrator, PlayerState, WorldState};

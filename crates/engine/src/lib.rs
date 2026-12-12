//! `engine` —— 权威确定性模拟（20 Hz tick、定点状态、指令日志、状态哈希）。
//!
//! 本任务建立权威世界状态（[`state`]）、确定性 RNG（[`rng`]）与状态哈希（[`hash`]）；
//! tick 循环与指令日志由后续任务填充。

pub mod hash;
pub mod rng;
pub mod state;

pub use hash::hash_state;
pub use protocol::*;
pub use rng::RngState;
pub use state::{Entity, MapState, MoveIntegrator, PlayerState, WorldState};

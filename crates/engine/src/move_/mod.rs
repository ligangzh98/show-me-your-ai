//! 移动子系统（Task 14）：确定性寻路（[`path`]）+ 移动积分器（[`integrator`]）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **确定性寻路（设计写死）**：路径代价整数（正交 1024 / 对角 1448 定点
//!   单位，与积分器推进量同口径）；邻居展开固定 8 序（[`path::NEIGHBOR_ORDER`]）；
//!   等代价 tie-break **先方向枚举序**（本任务单实体寻路、无跨实体竞争，
//!   最小 `EntityId` 序不适用——写死留档）；**禁浮点启发式**（整数 octile）。
//! - **移动积分（Q10 定点，Task 2 口径）**：速度 = [`crate::ruleset::ItemDef::speed`]
//!   （Q10 定点「格/tick」）；每 tick 位移 = `mul_trunc(speed, dt)`（dt = 1 tick）
//!   乘方向因子，**乘积截断余数进 [`crate::state::MoveIntegrator::remainder`]**
//!   逐 tick 结转——小增量吞零由此解决（最小可动速度单测钉死）。
//! - **跨格/取格单一确定性谓词** = [`cell_at`]（`pos.0 / COORD_SCALE` 地板取格，
//!   与 [`crate::map`] 锚点口径一致）：禁缓存判定位、禁各实现自行择 tick。
//! - **到达停**：pos 精确抵达目标格锚点（`to × COORD_SCALE`）即清
//!   [`crate::state::Entity::move_target`]；积余严格保留（丢 = 回放分叉）。
//! - 权威数值禁浮点；无 `HashMap`/墙钟。

pub mod integrator;
pub mod path;

pub use integrator::{cell_at, step_movement, step_movement_with_cache, MoveCache, DIAG_UNIT_FACTOR};
pub use path::{building_cells, find_path, find_path_blocked, COST_DIAG, COST_ORTHO, NEIGHBOR_ORDER};

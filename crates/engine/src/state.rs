//! 权威世界状态：确定性模拟的唯一真源。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - 权威状态**禁浮点**：字段一律整数或 [`Fixed`]（底层 `i64`）。
//! - 容器**禁 `HashMap`/`HashSet`**：键序稳定用 [`BTreeMap`]；序列用 `Vec`（编码序即写入序）。
//! - **每个字段都进状态哈希**（见 [`crate::hash::hash_state`]）；新增字段必须同步
//!   补哈希覆盖测试（`tests/unit/deterministic.rs` 穷举解构会强制你来）。
//! - **日志游标不是世界状态**：本文件任何结构都没有该字段；指令日志的回放游标
//!   属日志侧，绝不序列化进哈希。
//! - 本文件只放状态字段；模拟逻辑由后续任务在别处实现。

use std::collections::BTreeMap;

use protocol::{CommandKind, EntityId, Fixed, PlayerId};

use crate::rng::RngState;

/// 移动积分器：路径参数 + 每 tick 位移积分余数。
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MoveIntegrator {
    /// 沿路径的进度参数（整数，定点长度单位）。
    pub path_param: u64,
    /// 积分余数（[`Fixed`]，可为负）：逐 tick 累积不丢——丢它 = 回放分叉。
    pub remainder: Fixed,
}

/// 世界实体。字段随任务增长；每加字段必须同步哈希覆盖测试。
#[derive(Clone, PartialEq, Debug)]
pub struct Entity {
    pub id: EntityId,
    pub owner: PlayerId,
    pub kind: u32,
    pub pos_x: Fixed,
    pub pos_y: Fixed,
    pub hp: i64,
    pub move_int: MoveIntegrator,
    /// 当前指令（None = 无）。
    pub order: Option<CommandKind>,
}

/// 玩家权威状态（本任务最小字段，后续任务扩充）。
#[derive(Clone, PartialEq, Debug)]
pub struct PlayerState {
    /// 资金（整数，`MONEY_SCALE` = 1）。
    pub funds: i64,
}

/// 地图权威状态（本任务最小字段）。
#[derive(Clone, PartialEq, Debug)]
pub struct MapState {
    /// 格子数据（每格一字节；取值含义由后续任务定义）。
    pub cells: Vec<u8>,
}

/// 权威世界状态：状态哈希与回放确定性的比对对象。
#[derive(Clone, PartialEq, Debug)]
pub struct WorldState {
    /// 逻辑 tick 序号。
    pub tick: u64,
    /// 确定性 RNG 状态（含在哈希内）。
    pub rng: RngState,
    /// 玩家表（`BTreeMap` 自然键序，稳定）。
    pub players: BTreeMap<PlayerId, PlayerState>,
    /// 实体表（`BTreeMap` 按 `EntityId` 排序，稳定）。
    pub entities: BTreeMap<EntityId, Entity>,
    pub map: MapState,
}

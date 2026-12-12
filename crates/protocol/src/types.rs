//! 核心消息与世界量类型。
//!
//! 名字与字段为协议契约（后续任务全部依赖），勿改。
//! 所有 `i64` / `u64` / `Option<u64>` 字段走 [`crate::serde_int::strict_int`] 严格整数通道。

use serde::{Deserialize, Serialize};

pub type PlayerId = u8;
pub type EntityId = u64;
pub type ItemId = u32;

/// 定点数（底层 `i64`）。换算比例见 [`COORD_SCALE`] / [`HP_SCALE`] / [`MONEY_SCALE`]。
/// 算术 impl 见 `fixed.rs`（后续任务），本任务只定结构与常量。
#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Debug, Clone, Copy)]
pub struct Fixed(#[serde(with = "crate::serde_int::strict_int")] pub i64);

/// 坐标定点换算：每格的定点单位数。
pub const COORD_SCALE: i64 = 1024;
/// 生命值定点换算。
pub const HP_SCALE: i64 = 256;
/// 资金定点换算。
pub const MONEY_SCALE: i64 = 1;

/// 逻辑格坐标。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct GridPos {
    pub x: i32,
    pub y: i32,
}

/// 席位角色：参赛或旁观。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub enum Role {
    Player,
    Spectator,
}

/// 指令种类。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub enum CommandKind {
    Move { to: GridPos },
    Attack {
        #[serde(with = "crate::serde_int::strict_int")]
        target: EntityId,
    },
    Stop,
    Deploy,
    CancelDeploy,
    Build { item: ItemId },
    Place { item: ItemId, at: GridPos },
    Train { item: ItemId },
    SetRally { at: GridPos },
    Mine {
        // 缺键与显式 null 均为 None（跨语言对手写 JSON 友好，与 serde 标准 Option 语义一致）
        #[serde(default, with = "crate::serde_int::strict_int::opt_u64")]
        target: Option<EntityId>,
    },
    Resign,
}

/// 席位指令。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct PlayerCommand {
    pub player: PlayerId,
    #[serde(with = "crate::serde_int::strict_int")]
    pub seq: u64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub tick: u64,
    pub kind: CommandKind,
}

/// 握手消息：连接时先交换，元数据不符拒连。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Handshake {
    pub engine_version: String,
    pub ruleset_hash: String,
    pub map_hash: String,
    pub coord_scale: u32,
    pub hp_scale: u32,
    pub money_scale: u32,
    pub tick_hz: u32,
    pub slot: PlayerId,
    pub role: Role,
}

/// 单实体观察（过滤管线输出的空壳字段，后续任务扩充）。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct EntityView {
    #[serde(with = "crate::serde_int::strict_int")]
    pub id: EntityId,
    pub owner: PlayerId,
    pub kind: u32,
    #[serde(with = "crate::serde_int::strict_int")]
    pub pos_x: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub pos_y: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub hp: i64,
}

/// 经济摘要（空壳字段，后续任务扩充）。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct EconomySummary {
    #[serde(with = "crate::serde_int::strict_int")]
    pub funds: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub power_supply: i64,
    #[serde(with = "crate::serde_int::strict_int")]
    pub power_demand: i64,
}

/// 观察消息。
#[derive(Serialize, Deserialize, PartialEq, Debug, Clone)]
pub struct Observation {
    #[serde(with = "crate::serde_int::strict_int")]
    pub tick: u64,
    pub you: PlayerId,
    pub entities: Vec<EntityView>,
    pub economy: EconomySummary,
}

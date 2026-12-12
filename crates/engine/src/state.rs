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

use protocol::{CommandKind, EntityId, Fixed, ItemId, PlayerId};

use crate::rng::RngState;

/// 部署链生命周期状态（设计「部署过渡态」**状态转移表**的代码化，Task 9）。
///
/// 挂 [`Entity::deploy`]，取值对应设计三分类：
/// - `None` = **其它**（非部署链实体：普通单位/普通建筑——它们从不进转移表，
///   也**绝不**取 `BuildingComplete`，否则击溃判定会把兵营误当建造厂）；
/// - `Some(_)` = 部署链实体（建造手段类），**必属三态之一**，任意稳定状态
///   无「两者皆非」真空 tick。
///
/// **不变量**：`Some(_)` ⟺ 实体 `kind` 条目的 `ItemDef::build_method().is_some()`
/// （[`crate::ruleset::BuildMethod`] 建造手段类）。由
/// [`crate::deploy::initial_deploy_state`] 在实体创建时建立，由
/// [`crate::deploy`] 状态机转移保持。**部署是身份翻转，不是「MCV 套个状态」**：
/// [`crate::deploy::apply_deploy`] 校验通过后 `kind` 原子换成建造厂条目
/// （footprint/满血/电力/生产语义自然随条目），`from_item` 记住来源 MCV 条目；
/// [`crate::deploy::apply_cancel_deploy`] 按 `from_item` 还原。细化不变量：
/// `McvMobile` 的 `kind` 为 `DeployableFactory` 条目；`BuildingUnderConstruction`
/// / `BuildingComplete` 的 `kind` 为 `Conyard` 条目。血量绝对值保留、只**钳制**
/// 到翻转后条目的 `hp` 上限（≥ 1 约束不变，0 血走击毁边）。
///
/// 转移表（唯一入口 [`crate::deploy`]，只在 `step()` 指令应用阶段发生）：
/// 可机动 --部署--> 在建（progress 0）；在建 --施工完成--> 完成；
/// 在建 --玩家取消--> 可机动（带当前血量回退）；在建或完成 --血量归零-->
/// 实体消失（**不生成 MCV**）；完成态**无回退边**。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeployState {
    /// 可机动 MCV（建造手段）。
    McvMobile,
    /// 建造厂（在建）：带血量与施工进度，可被攻击。
    BuildingUnderConstruction {
        /// 施工进度（整数；推进量由生产系统供给，饱和不回绕）。
        progress: u32,
        /// 来源 MCV 条目 id（部署前的 `kind`）：取消回退用它还原条目。
        from_item: ItemId,
    },
    /// 建造厂（完成）：第一版无回退边（不可变回 MCV）。
    BuildingComplete {
        /// 来源 MCV 条目 id（部署前的 `kind`）；直接创建的建造厂 = 自身条目 id
        /// （无来源 MCV，完成态无回退边，该值不参与还原，仅保持编码完整）。
        from_item: ItemId,
    },
}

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
    /// 部署链生命周期状态（见 [`DeployState`]；`None` = 非部署链「其它」类）。
    pub deploy: Option<DeployState>,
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

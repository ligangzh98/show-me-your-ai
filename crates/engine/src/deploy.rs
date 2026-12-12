//! MCV 部署状态机：设计「部署过渡态」**状态转移表**的逐边代码化（Task 9）。
//!
//! # 转移表（设计写死，逐边实现）
//!
//! | 从 | 触发 | 到 | 入口 |
//! |----|------|----|------|
//! | 可机动基地车 | 部署指令生效（tick 边界） | 建造厂（在建） | [`apply_deploy`] |
//! | 建造厂（在建） | 施工进度完成 | 建造厂（完成） | [`complete_construction`] |
//! | 建造厂（在建） | 玩家取消（非致命中断） | 可机动基地车（带当前血量回退） | [`apply_cancel_deploy`] |
//! | 建造厂（在建）或（完成） | 血量归零（被击毁） | 实体消失 | [`apply_damage`] |
//! | 建造厂（完成） | —— | 第一版**无**回退边 | （边不存在） |
//!
//! # 语义契约
//!
//! - **状态迁移只发生在 `step()` 的指令应用阶段（tick 边界原子性）**：
//!   本模块的 `apply_*` 是唯一状态迁移入口，禁止在 tick 中间调用；每次调用
//!   **要么完整生效、要么整体拒绝**（`Err` 路径绝不改动世界）——tick 中间
//!   不得出现第三种状态。
//! - **取消 ≠ 击毁，两条边分开写死**：取消（[`apply_cancel_deploy`]）是玩家
//!   主动操作，回退 MCV 且**带当前血量**、不销毁实体；被击毁（[`apply_damage`]）
//!   是致命中断，`entities.remove` **直接消失**——不存在「被击毁后带血复活」，
//!   「打断」一词不存在于语义中。
//! - **完成态无回退边**：对完成建造厂取消/重复部署一律 [`CmdError::WrongState`]。
//! - 校验口径（[`apply_deploy`]）：实体存在 → 归属由调用方保证（指令应用阶段按
//!   `player_id` → `seq` 序派发）→ `BuildMethod::DeployableFactory` 类（与
//!   [`crate::map::validate_map`] / 击溃判定 Task 16 同源锚点）→ 地形/占地合法
//!   （复用 [`crate::map::can_place`]，排除自身碰撞）。
//! - 权威状态禁浮点；施工进度整数**饱和不回绕**。

use std::fmt;

use protocol::{EntityId, GridPos, COORD_SCALE};

use crate::map::{can_place, MapData, PlaceError};
use crate::ruleset::{BuildMethod, ItemDef, Ruleset};
use crate::state::{DeployState, WorldState};

/// 指令应用失败（状态机转移被拒的原因）。
#[derive(Debug, Clone, PartialEq)]
pub enum CmdError {
    /// 实体不存在。
    NoSuchEntity { id: EntityId },
    /// 实体条目非 [`BuildMethod::DeployableFactory`] 类（不具部署资格）。
    NotDeployable { id: EntityId },
    /// 转移表源态不符（如对完成态取消 / 对在建重复部署）。
    WrongState { id: EntityId },
    /// 地形/占地校验失败（复用 [`PlaceError`]）。
    Placement(PlaceError),
}

impl fmt::Display for CmdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CmdError::NoSuchEntity { id } => write!(f, "实体不存在: {id}"),
            CmdError::NotDeployable { id } => write!(f, "实体 {id} 条目非可部署建造手段类"),
            CmdError::WrongState { id } => write!(f, "实体 {id} 不在转移表该边的源态"),
            CmdError::Placement(e) => write!(f, "部署地形/占地校验失败: {e}"),
        }
    }
}

impl std::error::Error for CmdError {}

/// 实体创建时的部署态初值（不变量 `Some(_)` ⟺ 建造手段类的建立点）：
/// [`BuildMethod::DeployableFactory`] → [`DeployState::McvMobile`]；
/// [`BuildMethod::Conyard`] → [`DeployState::BuildingComplete`]；其余 → `None`（其它类）。
pub fn initial_deploy_state(def: &ItemDef) -> Option<DeployState> {
    match def.build_method() {
        Some(BuildMethod::DeployableFactory) => Some(DeployState::McvMobile),
        Some(BuildMethod::Conyard) => Some(DeployState::BuildingComplete),
        None => None,
    }
}

/// 边 1：可机动 MCV --部署指令生效（tick 边界）--> 建造厂（在建）。
///
/// 校验（失败整体拒绝，世界不变）：实体存在 → `BuildMethod::DeployableFactory`
/// 类 → 转移表源态为 [`DeployState::McvMobile`] → 地形/占地合法（[`can_place`]）。
/// 生效即原子转 [`DeployState::BuildingUnderConstruction { progress: 0 }`]：
/// **血量/位置/条目/积分器原样携带**（「带血量与施工进度」）。
pub fn apply_deploy(
    map: &MapData,
    world: &mut WorldState,
    rules: &Ruleset,
    id: EntityId,
) -> Result<(), CmdError> {
    let e = world.entities.get(&id).ok_or(CmdError::NoSuchEntity { id })?;
    // 建造手段类锚点：仅 `DeployableFactory` 类有部署边（与地图校验/击溃判定同源）。
    let is_deployable_factory = rules
        .items
        .get(&e.kind)
        .map(|d| d.build_method() == Some(BuildMethod::DeployableFactory))
        .unwrap_or(false);
    if !is_deployable_factory {
        return Err(CmdError::NotDeployable { id });
    }
    // 转移表源态：仅「可机动 MCV」有部署边（在建/完成均无）。
    if e.deploy != Some(DeployState::McvMobile) {
        return Err(CmdError::WrongState { id });
    }
    // 地形/占地合法：自身占地（条目 footprint @ pos 左上角格）须可建且无碰撞。
    // 自碰撞排除：把自身移出探针世界后调 Task 8 同源校验（只读探针，失败即整体拒绝）。
    let kind = e.kind;
    let at = GridPos {
        x: e.pos_x.0.div_euclid(COORD_SCALE) as i32,
        y: e.pos_y.0.div_euclid(COORD_SCALE) as i32,
    };
    let mut probe = world.clone();
    probe.entities.remove(&id);
    can_place(map, &probe, rules, kind, at).map_err(CmdError::Placement)?;

    // 原子转移：校验全过才动状态（唯一写点）。
    world.entities.get_mut(&id).expect("实体已存在").deploy =
        Some(DeployState::BuildingUnderConstruction { progress: 0 });
    Ok(())
}

/// 边 3：建造厂（在建） --玩家取消（非致命中断）--> 可机动 MCV，**血量原样保留**。
///
/// 仅在建态可取消；完成态无回退边、机动态无自环，一律 [`CmdError::WrongState`]。
pub fn apply_cancel_deploy(world: &mut WorldState, id: EntityId) -> Result<(), CmdError> {
    let e = world.entities.get_mut(&id).ok_or(CmdError::NoSuchEntity { id })?;
    if !matches!(e.deploy, Some(DeployState::BuildingUnderConstruction { .. })) {
        return Err(CmdError::WrongState { id });
    }
    // 回退边与击毁边严格分开：取消不销毁实体、不改血量；击毁不复活。
    e.deploy = Some(DeployState::McvMobile);
    Ok(())
}

/// 施工进度推进（骨架钩子：推进量由生产系统 Task 12 按 tick 供给）。
///
/// 仅在建态可推进；进度**饱和不回绕**（确定性整数），返回推进后的新进度。
/// 「施工完成」是独立边（[`complete_construction`]），本函数不做完成判定。
pub fn advance_construction(
    world: &mut WorldState,
    id: EntityId,
    amount: u32,
) -> Result<u32, CmdError> {
    let e = world.entities.get_mut(&id).ok_or(CmdError::NoSuchEntity { id })?;
    match &mut e.deploy {
        Some(DeployState::BuildingUnderConstruction { progress }) => {
            *progress = progress.saturating_add(amount);
            Ok(*progress)
        }
        _ => Err(CmdError::WrongState { id }),
    }
}

/// 边 2：建造厂（在建） --施工进度完成--> 建造厂（完成）。
///
/// 完成判定（何时算「施工完成」）由生产系统 Task 12 供给；本函数只做转移。
/// 完成态无回退边（对完成态调用一律 [`CmdError::WrongState`]）。
pub fn complete_construction(world: &mut WorldState, id: EntityId) -> Result<(), CmdError> {
    let e = world.entities.get_mut(&id).ok_or(CmdError::NoSuchEntity { id })?;
    if !matches!(e.deploy, Some(DeployState::BuildingUnderConstruction { .. })) {
        return Err(CmdError::WrongState { id });
    }
    e.deploy = Some(DeployState::BuildingComplete);
    Ok(())
}

/// 边 4：血量归零（被击毁）--> 实体消失（战斗系统 Task 15 的伤害入口）。
///
/// 扣血（整数、饱和）后 `hp ≤ 0` → `entities.remove` **直接消失**——
/// **不生成 MCV**（取消与击毁是两条分开的边，不存在「被击毁后带血复活」）。
/// 返回是否死亡：实体不存在或 `dmg ≤ 0` → `false`（非死亡事件，无副作用）。
pub fn apply_damage(world: &mut WorldState, id: EntityId, dmg: i64) -> bool {
    let hp = match world.entities.get_mut(&id) {
        Some(e) if dmg > 0 => {
            e.hp = e.hp.saturating_sub(dmg);
            e.hp
        }
        _ => return false,
    };
    if hp <= 0 {
        world.entities.remove(&id);
        return true;
    }
    false
}

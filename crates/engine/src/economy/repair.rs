//! 建筑**维修**与**出售**（RA2 的维修扳手 / 出售按钮）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **维修**（[`apply_repair`] + [`tick_repairs`]）：仅限**己方、已完成**的建筑。
//!   每 tick 修复 `max_hp / 200`（至少 1 HP），并按修复量扣款
//!   `cost × heal / max_hp`（至少 1 资金；整数、i128 中间值）；资金不足则**暂停**
//!   （不修复、不扣款，下 tick 继续尝试）；修满自动结束（`repairing = false`）。
//! - **出售**（[`apply_sell`]）：仅限己方已完成建筑；**立即移除**并退款
//!   `cost × hp / max_hp / 2`（50%，按当前血量折价）。移除前先走
//!   [`on_building_destroyed`]（生产建筑出售 = 取消该类队列并退已付），
//!   随后清理全场对它的攻击引用。
//! - 两者都**不得**动他人实体（归属过滤）；在建建筑（MCV 部署施工态）不可维修/出售。
//! - 权威状态：`Entity::repairing` 入状态哈希（[`crate::hash`]）。
//! - 数值全整数、无浮点、无墙钟。

use protocol::EntityId;

use crate::deploy::CmdError;
use crate::economy::production::on_building_destroyed;
use crate::ruleset::{ItemCategory, Ruleset};
use crate::state::WorldState;

/// 每 tick 修复比例的分母（`max_hp / 200` ≈ 0.5%/tick，20 Hz 下满血约 10 秒）。
const REPAIR_DIVISOR: i64 = 200;

/// 开始/取消维修（`on = true` 开始或继续，`false` 取消）。
pub fn apply_repair(
    world: &mut WorldState,
    rules: &Ruleset,
    player: protocol::PlayerId,
    building: EntityId,
    on: bool,
) -> Result<(), CmdError> {
    let Some(e) = world.entities.get(&building) else {
        return Err(CmdError::NoSuchEntity { id: building });
    };
    if e.owner != player {
        return Err(CmdError::NoSuchEntity { id: building });
    }
    let Some(def) = rules.items.get(&e.kind) else {
        return Err(CmdError::UnknownItem { item: e.kind });
    };
    if def.category != ItemCategory::Building {
        return Err(CmdError::NoSuchEntity { id: building });
    }
    if matches!(e.deploy, Some(crate::state::DeployState::BuildingUnderConstruction { .. })) {
        return Err(CmdError::WrongState { id: building });
    }
    if let Some(e) = world.entities.get_mut(&building) {
        // 满血时不允许进入维修状态（避免无意义扣款循环）。
        let full = rules.items.get(&e.kind).map(|d| e.hp >= d.hp).unwrap_or(true);
        e.repairing = on && !full;
    }
    Ok(())
}

/// 出售建筑：立即移除 + 50% 折价退款（按当前血量比例）。
pub fn apply_sell(
    world: &mut WorldState,
    rules: &Ruleset,
    player: protocol::PlayerId,
    building: EntityId,
) -> Result<(), CmdError> {
    let Some(e) = world.entities.get(&building) else {
        return Err(CmdError::NoSuchEntity { id: building });
    };
    if e.owner != player {
        return Err(CmdError::NoSuchEntity { id: building });
    }
    let Some(def) = rules.items.get(&e.kind) else {
        return Err(CmdError::UnknownItem { item: e.kind });
    };
    if def.category != ItemCategory::Building {
        return Err(CmdError::NoSuchEntity { id: building });
    }
    if matches!(e.deploy, Some(crate::state::DeployState::BuildingUnderConstruction { .. })) {
        return Err(CmdError::WrongState { id: building });
    }
    let (max_hp, cost) = (def.hp.max(1), def.cost.max(0));
    let hp = e.hp.clamp(0, max_hp);
    let refund = ((i128::from(cost) * i128::from(hp)) / i128::from(max_hp) / 2) as i64;

    // 生产建筑被出售：取消该类别队列并退「已付」（复用被毁口径）。
    on_building_destroyed(world, building, rules);
    world.entities.remove(&building);
    // 全场对它的攻击/追击引用清理（与死亡处置同口径：显式追击清 move_target；
    // 移动中还击的自动目标保留独立移动指令）。
    for e in world.entities.values_mut() {
        if e.attack_target == Some(building) {
            e.attack_target = None;
            if !e.auto_attack {
                e.move_target = None;
                e.move_int.path_param = 0;
            }
            e.auto_attack = false;
        }
    }
    if let Some(p) = world.players.get_mut(&player) {
        p.funds = p.funds.saturating_add(refund);
    }
    Ok(())
}

/// 每 tick 推进维修（模拟步进阶段；按 `EntityId` 升序，确定性）。
pub fn tick_repairs(world: &mut WorldState, rules: &Ruleset) {
    let ids: Vec<EntityId> = world
        .entities
        .values()
        .filter(|e| e.repairing)
        .map(|e| e.id)
        .collect();
    for id in ids {
        let (owner, kind, hp) = {
            let Some(e) = world.entities.get(&id) else { continue };
            (e.owner, e.kind, e.hp)
        };
        let Some(def) = rules.items.get(&kind) else { continue };
        let max_hp = def.hp.max(1);
        if hp >= max_hp {
            if let Some(e) = world.entities.get_mut(&id) {
                e.repairing = false;
            }
            continue;
        }
        let heal = (max_hp / REPAIR_DIVISOR).max(1).min(max_hp - hp);
        let pay = ((i128::from(def.cost.max(0)) * i128::from(heal)) / i128::from(max_hp))
            .max(1) as i64;
        let funds = world.players.get(&owner).map(|p| p.funds).unwrap_or(0);
        if funds < pay {
            continue; // 资金不足：本 tick 暂停维修（不扣款），有钱后继续
        }
        if let Some(p) = world.players.get_mut(&owner) {
            p.funds -= pay;
        }
        if let Some(e) = world.entities.get_mut(&id) {
            e.hp = (hp + heal).min(max_hp);
            if e.hp >= max_hp {
                e.repairing = false;
            }
        }
    }
}

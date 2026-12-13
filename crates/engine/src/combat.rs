//! 战斗与伤害定点结算（Task 15）：`Attack` 指令的执行器——射程判定、冷却节奏、
//! 伤害定点结算与死亡处置。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **相位**：[`tick_combat`] 在 **② 模拟步进**阶段调用、**先于**
//!   [`crate::move_::step_movement`]（[`crate::engine::Engine::step`] 相位注释
//!   同口径）——① 设的攻击目标**同 tick** 起追击/开火，与 `Move` 同 tick 起步
//!   同口径。
//! - **交战触发**：只有显式 `Attack` 指令（[`crate::state::Entity::attack_target`]）
//!   交战；**自动索敌/巡逻留后续任务**（v1 只有显式指令交战）。
//! - **交战循环（v1 极简）**：有攻击目标的实体按 `EntityId` 升序结算（顺序写死
//!   ——同 tick 内先死者的还击打不出）：目标死亡/丢失 → 清目标（连同追击
//!   [`crate::state::Entity::move_target`]，防悬空）；射程内 → 站桩开火
//!   （清追击移动目标），冷却到点打一发；射程外 → **追击**——v1 简化：逐 tick
//!   把 [`crate::state::Entity::move_target`] 重设为目标**当前格锚点**，复用
//!   [`crate::move_::step_movement`] 沿 [`crate::move_::find_path`] 路径推进
//!   （不预测目标移动、无走打微操）。无武器/条目缺失 → 不能交战（清目标）。
//! - **射程口径（v1）**：双方 [`crate::move_::cell_at`] 格的**切比雪夫距离** ≤
//!   `range`（[`crate::ruleset::WeaponDef::range`]，整数格）；不计占地/朝向
//!   （footprint 建筑以锚点格计——v1 简化）。
//! - **冷却节奏**：开火置 `attack_cooldown = cooldown_ticks`；交战中（有攻击
//!   目标）每 tick 递减 1、归零方可再开火——`cooldown_ticks = N` 即 **N tick
//!   一发**（0 = 每 tick 一发）；脱离交战冻结（再交战续用）。
//! - **伤害定点结算（设计写死）**：护甲减伤百分比走**统一定点乘除**
//!   `damage × armor_permille / 1000`，**trunc 向零**（[`Fixed::mul_pct_trunc`]
//!   同规：i128 中间值、溢出饱和 + [`protocol::take_overflow_event`]）——单点
//!   [`damage_after_armor`]；扣血饱和（[`apply_damage`]）。
//! - **死亡（Task 12 硬纪律）**：`hp ≤ 0` → **先**
//!   [`crate::economy::production::on_building_destroyed`]（读实体表按
//!   [`crate::ruleset::ItemDef::produces`] 退款——**必须在实体移除之前**调用，
//!   顺序反了退款读不到实体，测试钉）**再** `entities.remove`，随后清理全表
//!   对死者的 `attack_target` 引用并解除其交战（清追击 `move_target`）。
//! - v1 无友伤限制（`Attack` 目标不校验阵营：中立/自伤数据层面允许）；矿车
//!   自动采集与战斗的行为互斥（`Attack` 不触发矿车接管）留后续任务。
//! - 权威数值禁浮点；无 `HashMap`/墙钟。

use protocol::{EntityId, Fixed};

use crate::move_::cell_at;
use crate::ruleset::{Ruleset, DEFAULT_ARMOR_PERMILLE};
use crate::state::WorldState;

/// 伤害定点结算（**统一定点乘除**单点）：`damage × armor_permille / 1000`，
/// trunc 向零（[`Fixed::mul_pct_trunc`] 同规：i128 中间值、溢出饱和 + 溢出事件）。
/// 负向同规（奇对称）：`f(-x) = -f(x)`。`armor_permille` 为**目标**护甲
/// （[`crate::ruleset::ItemDef::armor_permille`]，750 = 承受 75%）。
pub fn damage_after_armor(damage: i64, armor_permille: i64) -> i64 {
    Fixed(damage).mul_pct_trunc(armor_permille).0
}

/// 扣血并处置击毁（死亡单点；[`crate::deploy`] 击毁边 4 的实现落点）。
///
/// `dmg` = 结算后伤害（护甲减伤先走 [`damage_after_armor`]）；实体不存在或
/// `dmg ≤ 0` → `false`（非死亡事件，无副作用）。`hp ≤ 0` → 击毁：**先**
/// [`crate::economy::production::on_building_destroyed`]（生产建筑按剩余进度
/// 退款；Task 12 硬纪律——必须在实体移除**之前**调用）**再** `entities.remove`，
/// 随后清理全表对死者的 [`crate::state::Entity::attack_target`] 引用并解除其
/// 交战（清追击 [`crate::state::Entity::move_target`]，防悬空——确定性红线）。
/// 返回是否死亡。
pub fn apply_damage(world: &mut WorldState, rules: &Ruleset, id: EntityId, dmg: i64) -> bool {
    let hp = match world.entities.get_mut(&id) {
        Some(e) if dmg > 0 => {
            e.hp = e.hp.saturating_sub(dmg);
            e.hp
        }
        _ => return false,
    };
    if hp > 0 {
        return false;
    }
    // Task 12 硬纪律：退款读实体表（按 id 解析归属席位与条目），必须先于移除。
    crate::economy::production::on_building_destroyed(world, id, rules);
    world.entities.remove(&id);
    // 死亡引用清理：全表清 attack_target == Some(id)，其追击 move_target 作废
    //（有攻击目标 ⟹ 无独立移动指令——Move/Stop/Mine 均清攻击目标，故可一并清）。
    for e in world.entities.values_mut() {
        if e.attack_target == Some(id) {
            e.attack_target = None;
            e.move_target = None;
            e.move_int.path_param = 0;
        }
    }
    true
}

/// 逐 tick 战斗结算（模拟步进阶段调用、**先于** [`crate::move_::step_movement`]；
/// 语义契约见模块文档）。
pub fn tick_combat(world: &mut WorldState, rules: &Ruleset) {
    // 按 EntityId 升序（BTreeMap 键序）逐实体结算——顺序写死。
    let ids: Vec<EntityId> = world
        .entities
        .values()
        .filter(|e| e.attack_target.is_some())
        .map(|e| e.id)
        .collect();
    for id in ids {
        engage(world, rules, id);
    }
}

/// 单实体交战步进（模块契约的单实体展开；实体/目标已亡 → 零效果）。
fn engage(world: &mut WorldState, rules: &Ruleset, id: EntityId) {
    // 取交战快照（目标/冷却/武器/位置）。无武器/条目缺失 = 不能交战（v1：清目标）。
    let (target_id, mut cooldown, weapon, ax, ay) = {
        let Some(e) = world.entities.get(&id) else { return };
        let Some(target) = e.attack_target else { return };
        let Some(def) = rules.items.get(&e.kind) else {
            clear_engagement(world, id);
            return;
        };
        let Some(weapon) = def.weapon.clone() else {
            clear_engagement(world, id);
            return;
        };
        (target, e.attack_cooldown, weapon, e.pos_x, e.pos_y)
    };
    // 目标死亡/丢失 → 解除交战（清攻击目标与追击移动目标）。
    let Some(target) = world.entities.get(&target_id) else {
        clear_engagement(world, id);
        return;
    };
    let (tx, ty) = (target.pos_x, target.pos_y);
    let armor = rules
        .items
        .get(&target.kind)
        .map(|d| d.armor_permille)
        .unwrap_or(DEFAULT_ARMOR_PERMILLE);

    // 冷却逐 tick 递减（交战中才计；脱离交战冻结）。
    cooldown = cooldown.saturating_sub(1);

    // 射程判定（v1：双方取格切比雪夫距离，见模块文档）。
    let ac = cell_at(ax, ay);
    let tc = cell_at(tx, ty);
    let dist = (i64::from(ac.x) - i64::from(tc.x))
        .abs()
        .max((i64::from(ac.y) - i64::from(tc.y)).abs());
    if dist <= weapon.range {
        // 射程内：站桩开火（清追击移动目标）；冷却到点打一发。
        hold(world, id);
        if cooldown == 0 {
            let dmg = damage_after_armor(weapon.damage, armor);
            apply_damage(world, rules, target_id, dmg);
            cooldown = weapon.cooldown_ticks;
        }
    } else {
        // 射程外：追击——move_target 逐 tick 重设为目标当前格（v1 简化），
        // 换 leg 清路径进度（与 apply_command 的 Move 同口径）。
        chase(world, id, tc);
    }
    if let Some(e) = world.entities.get_mut(&id) {
        e.attack_cooldown = cooldown;
    }
}

/// 解除交战：清攻击目标 + 追击移动目标（新腿/到达口径清 leg 进度）。
fn clear_engagement(world: &mut WorldState, id: EntityId) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.attack_target = None;
        e.move_target = None;
        e.move_int.path_param = 0;
    }
}

/// 射程内站桩：清追击移动目标（leg 进度清零；积余严格保留）。
fn hold(world: &mut WorldState, id: EntityId) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.move_target = None;
        e.move_int.path_param = 0;
    }
}

/// 追击：移动目标重设为目标当前格锚点（未变则不动，路径进度继续累计）。
fn chase(world: &mut WorldState, id: EntityId, target_cell: protocol::GridPos) {
    if let Some(e) = world.entities.get_mut(&id) {
        if e.move_target.as_ref() != Some(&target_cell) {
            e.move_target = Some(target_cell);
            e.move_int.path_param = 0;
        }
    }
}

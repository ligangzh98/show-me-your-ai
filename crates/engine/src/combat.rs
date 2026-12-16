//! 战斗与伤害定点结算（Task 15）：`Attack` 指令的执行器——射程判定、冷却节奏、
//! 伤害定点结算与死亡处置。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **相位**：[`tick_combat`] 在 **② 模拟步进**阶段调用、**先于**
//!   [`crate::move_::step_movement`]（[`crate::engine::Engine::step`] 相位注释
//!   同口径）——① 设的攻击目标**同 tick** 起追击/开火，与 `Move` 同 tick 起步
//!   同口径。
//! - **交战触发**：显式 `Attack` 指令设置攻击目标（可追击）；此外**守备自动索敌**：
//!   有武器、没有攻击目标的实体（**含移动中的单位**）每 tick 自动锁定**武器射程内**
//!   最近的敌方实体（等距取最小 `EntityId`，确定性），并标记
//!   [`crate::state::Entity::auto_attack`]——这类目标**绝不追击**：空闲守备只原地
//!   开火，移动中的单位**只开火、不打断移动**；目标走出射程就放弃（否则每来一波
//!   敌人驻军就被拖走一段，站位越跑越远）。
//!   显式 `Move`/`Stop`/`Mine` 会清攻击目标（接管）；**显式 `Attack` 永远优先**。
//! - **有序攻击也会打「眼前的敌人」**：`Attack` 的目标仍在（追击/集火），但只要射程内
//!   出现**任何**敌人（目标或路过的敌军），就先原地开火（目标保持、不换目标）；
//!   打完/走开再继续追原目标。否则两支军队会互相穿过、只拆建筑，完全不交战。
//! - **交战循环（v1 极简、同时结算）**：有攻击目标的实体按 `EntityId` 升序
//!   **收集本 tick 的射击**（目标/冷却/走位），随后统一扣血——先死者的还击也打得
//!   出，消除「低 `EntityId`/低席位先开火」的先后手优势：目标死亡/丢失 → 清目标
//!   （显式攻击连同追击 [`crate::state::Entity::move_target`] 一起清；自动目标只清
//!   目标、保留独立移动）；射程内 → 站桩开火（移动中的自动目标只开火、不站桩），
//!   冷却到点打一发；射程外 → **追击**——把
//!   [`crate::state::Entity::move_target`] 重设为目标的**外围槽位**（见下），
//!   复用 [`crate::move_::step_movement`] 沿 [`crate::move_::find_path`] 路径
//!   推进（不预测目标移动、无走打微操）。无武器/条目缺失 → 不能交战（清目标）。
//! - **围攻槽位（多单位不叠）**：追击目标不是目标锚点格，而是「**能开火**且不在
//!   目标占地内」的外围格——候选按 `(x, y)` 升序、以 `id % len` 为起点扫描，
//!   跳过被占（按条目 footprint 判占地）与被**更小 id** 实体认领的格；因此 N 个
//!   单位围同一目标会各占一格，不会全部挤在目标身上。全部不可用 → 退回锚点格
//!   （兜底不阻塞）。id 优先级（而非先到先得）避免互相挤走、来回抖。
//! - **射程口径（v1）**：双方 [`crate::move_::cell_at`] 格的**切比雪夫距离** ≤
//!   `range`（[`crate::ruleset::WeaponDef::range`]，整数格）；不计占地/朝向
//!   （footprint 建筑以锚点格计——v1 简化）。槽位候选与射程**同口径**，保证
//!   到位即可开火（否则会站在射程外干等）。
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
//!   对死者的 `attack_target` 引用并解除其交战（显式追击清 `move_target`；
//!   移动中的自动目标保留独立移动）。
//! - v1 无友伤限制（`Attack` 目标不校验阵营：中立/自伤数据层面允许）；矿车
//!   自动采集与战斗的行为互斥（`Attack` 不触发矿车接管）留后续任务。
//! - 权威数值禁浮点；无 `HashMap`/墙钟。

use std::collections::{BTreeMap, BTreeSet};

use protocol::{EntityId, Fixed, PlayerId};

use crate::move_::cell_at;
use crate::ruleset::{Ruleset, DEFAULT_ARMOR_PERMILLE};
use crate::state::WorldState;
use crate::teams::TeamAssignment;

/// 每 tick 战斗开始预建的槽位索引：所有实体占地格 + 每个 `move_target` 格 → 认领 id 集合。
/// 替代 `attack_slot` 中逐格遍历全部实体的 `occupied()` / `claimed_by_lower_id()`。
struct SlotIndex {
    occupied: BTreeSet<(i32, i32)>,
    claimed: BTreeMap<(i32, i32), BTreeSet<EntityId>>,
}

impl SlotIndex {
    fn new(world: &WorldState, rules: &Ruleset) -> Self {
        let mut occupied = BTreeSet::new();
        let mut claimed: BTreeMap<(i32, i32), BTreeSet<EntityId>> = BTreeMap::new();
        for e in world.entities.values() {
            let ex = e.pos_x.0.div_euclid(protocol::COORD_SCALE) as i32;
            let ey = e.pos_y.0.div_euclid(protocol::COORD_SCALE) as i32;
            let (fw, fh) = rules
                .items
                .get(&e.kind)
                .map(|d| ((d.footprint.0 as i32).max(1), (d.footprint.1 as i32).max(1)))
                .unwrap_or((1, 1));
            for dy in 0..fh {
                for dx in 0..fw {
                    occupied.insert((ex + dx, ey + dy));
                }
            }
            if let Some(c) = e.move_target {
                claimed.entry((c.x, c.y)).or_default().insert(e.id);
            }
        }
        SlotIndex { occupied, claimed }
    }

    fn claimed_by_lower_id(&self, id: EntityId, c: &protocol::GridPos) -> bool {
        self.claimed
            .get(&(c.x, c.y))
            .and_then(|ids| ids.iter().next())
            .map_or(false, |&min_id| min_id < id)
    }

    /// 实体本 tick 改了 `move_target`（追击重设或站桩清空）后同步认领索引。
    fn update_claim(&mut self, id: EntityId, old: Option<protocol::GridPos>, new: Option<protocol::GridPos>) {
        if old == new {
            return;
        }
        if let Some(c) = old {
            let key = (c.x, c.y);
            if let Some(ids) = self.claimed.get_mut(&key) {
                ids.remove(&id);
                if ids.is_empty() {
                    self.claimed.remove(&key);
                }
            }
        }
        if let Some(c) = new {
            self.claimed.entry((c.x, c.y)).or_default().insert(id);
        }
    }
}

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
/// 交战（显式追击清 [`crate::state::Entity::move_target`]；移动中的自动目标保留
/// 独立移动——防悬空，同时不打断玩家已下的移动指令）。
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
    // E9（审查 D5）：死亡处置统一走 lifecycle::remove_entity（退款钩子先于移除，
    // 随后清理全表对死者的引用）。
    crate::lifecycle::remove_entity(world, rules, id);
    true
}

/// 逐 tick 战斗结算（模拟步进阶段调用、**先于** [`crate::move_::step_movement`]；
/// 语义契约见模块文档）。
pub fn tick_combat(world: &mut WorldState, rules: &Ruleset) {
    tick_combat_with_teams(world, rules, &TeamAssignment::ffa(world.players.len()));
}

/// 队伍感知的战斗结算：同队实体既不被自动索敌，也不吃队友的「顺手还击」。
/// 规则与 [`tick_combat`] 完全一致，只是敌我判定从 `owner` 换成 `teams.same_team`。
pub fn tick_combat_with_teams(
    world: &mut WorldState,
    rules: &Ruleset,
    teams: &TeamAssignment,
) {
    // ⓪ 槽位索引（PF1）与目标桶（PF2）：本 tick 一次预建。
    let mut slot_index = SlotIndex::new(world, rules);
    let target_index = TargetIndex::new(world, rules);
    // ① 守备自动索敌（只给「空闲且有武器」的实体挂目标；显式目标不覆盖）。
    acquire_targets(world, rules, teams, &target_index);
    // ② 按 EntityId 升序（BTreeMap 键序）逐实体结算——顺序写死。
    let ids: Vec<EntityId> = world
        .entities
        .values()
        .filter(|e| e.attack_target.is_some())
        .map(|e| e.id)
        .collect();
    // 先按 EntityId 升序收集全部射击（规划阶段），再统一扣血——同时结算，
    // 先被击毁的单位本 tick 的还击仍然生效（不产生席位/ id 先手优势）。
    let mut shots: Vec<(EntityId, EntityId, i64)> = Vec::new();
    for id in ids {
        let old_mt = world.entities.get(&id).and_then(|e| e.move_target);
        if let Some((target, dmg)) = engage(world, rules, id, teams, &slot_index, &target_index) {
            shots.push((id, target, dmg));
        }
        let new_mt = world.entities.get(&id).and_then(|e| e.move_target);
        slot_index.update_claim(id, old_mt, new_mt);
    }
    for &(_attacker, target, dmg) in &shots {
        apply_damage(world, rules, target, dmg);
    }
    // 反击：有武器且能移动的单位被**射程外**敌人击中、且当前无反擊目标时，
    // 锁定攻击者并主动靠近（按有序攻击追击；到达射程后原地开火）。
    // 静止不可移动的守备（建筑/速度 0）与本来已有目标的单位不改变目标。
    let mut retaliate: Vec<(EntityId, EntityId)> = Vec::new();
    for &(attacker, target, dmg) in &shots {
        if dmg <= 0 || retaliate.iter().any(|(v, _)| *v == target) {
            continue;
        }
        let (Some(v), Some(a)) = (world.entities.get(&target), world.entities.get(&attacker)) else {
            continue; // 目标已被击毁 / 攻击者同 tick 被击毁
        };
        if teams.same_team(v.owner, a.owner)
            || v.attack_target.is_some()
            // 玩家指令优先：移动中（有 move_target）不放弃原移动指令；
            // 显式 Stop（原地待命）也不自动追出去。
            || v.move_target.is_some()
            || matches!(v.order, Some(crate::state::OrderSummary::Stop))
        {
            continue;
        }
        let Some(def) = rules.items.get(&v.kind) else { continue };
        if def.weapon.is_some() && def.speed > 0 {
            retaliate.push((target, attacker));
        }
    }
    for (victim, attacker) in retaliate {
        if let Some(v) = world.entities.get_mut(&victim) {
            if v.attack_target.is_none() && v.move_target.is_none() {
                v.attack_target = Some(attacker);
                v.auto_attack = false;
                v.move_int.path_param = 0;
            }
        }
    }
}

/// 8×8 格目标的桶索引（PF2）：一次构造，供守备索敌与射程内最近目标查询按桶扫描。
struct TargetEntry {
    id: EntityId,
    owner: PlayerId,
    cell: protocol::GridPos,
    armor: i64,
}

struct TargetIndex {
    buckets: BTreeMap<(i32, i32), Vec<TargetEntry>>,
}

impl TargetIndex {
    fn new(world: &WorldState, rules: &Ruleset) -> Self {
        let mut buckets: BTreeMap<(i32, i32), Vec<TargetEntry>> = BTreeMap::new();
        for e in world.entities.values() {
            let c = cell_at(e.pos_x, e.pos_y);
            let armor = rules
                .items
                .get(&e.kind)
                .map(|d| d.armor_permille)
                .unwrap_or(DEFAULT_ARMOR_PERMILLE);
            buckets
                .entry((c.x.div_euclid(8), c.y.div_euclid(8)))
                .or_default()
                .push(TargetEntry { id: e.id, owner: e.owner, cell: c, armor });
        }
        TargetIndex { buckets }
    }

    /// 遍历中心格 `from` 周围切比雪夫距离 `range` 覆盖到的所有桶。
    fn for_each_in_range(
        &self,
        from: protocol::GridPos,
        range: i64,
        mut f: impl FnMut(&TargetEntry),
    ) {
        let (lo_x, hi_x) = (i64::from(from.x) - range, i64::from(from.x) + range);
        let (lo_y, hi_y) = (i64::from(from.y) - range, i64::from(from.y) + range);
        let bx0 = lo_x.div_euclid(8) as i32;
        let bx1 = hi_x.div_euclid(8) as i32;
        let by0 = lo_y.div_euclid(8) as i32;
        let by1 = hi_y.div_euclid(8) as i32;
        for by in by0..=by1 {
            for bx in bx0..=bx1 {
                if let Some(list) = self.buckets.get(&(bx, by)) {
                    for entry in list {
                        f(entry);
                    }
                }
            }
        }
    }
}

/// 射程内最近的可打目标（切比雪夫格距；等距取最小 `EntityId`，确定性）。
///
/// 包含**所有敌方实体** + 当前 `ordered` 目标（即使目标是友军，显式友伤口径不变）。
/// `ordered` 是「同一目标优先」的提示：等距时先选当前攻击目标，避免两军交错
/// 时每 tick 在等距目标间抖动。**不修改任何状态**——有序攻击的「顺手还击」用它。
fn nearest_target_in_range(
    world: &WorldState,
    index: &TargetIndex,
    shooter: EntityId,
    from: protocol::GridPos,
    range: i64,
    ordered: EntityId,
    teams: &TeamAssignment,
) -> Option<(EntityId, i64)> {
    let owner = world.entities.get(&shooter)?.owner;
    let mut best: Option<(i64, u8, EntityId, i64)> = None;
    index.for_each_in_range(from, range, |e| {
        if e.id == shooter || (teams.same_team(e.owner, owner) && e.id != ordered) {
            return;
        }
        let dist = (i64::from(from.x) - i64::from(e.cell.x))
            .abs()
            .max((i64::from(from.y) - i64::from(e.cell.y)).abs());
        if dist > range {
            return;
        }
        let is_ordered = u8::from(e.id != ordered);
        let better = match best {
            None => true,
            Some((bd, bo, bid, _)) => (dist, is_ordered, e.id) < (bd, bo, bid),
        };
        if better {
            best = Some((dist, is_ordered, e.id, e.armor));
        }
    });
    best.map(|(_, _, id, armor)| (id, armor))
}

/// 守备自动索敌（每 tick 在 [`tick_combat`] 开头、按 `EntityId` 升序）：
/// 只处理「有武器 + 无攻击目标」的实体（**含移动中的单位**）；锁定射程内最近敌方
/// 实体。移动中的单位只开火、不打断移动；空闲守备只原地开火、不追击。
fn acquire_targets(
    world: &mut WorldState,
    rules: &Ruleset,
    teams: &TeamAssignment,
    index: &TargetIndex,
) {
    let ids: Vec<EntityId> = world.entities.keys().copied().collect();
    for id in ids {
        let Some(e) = world.entities.get(&id) else { continue };
        if e.attack_target.is_some() {
            continue;
        }
        let Some(weapon) = rules.items.get(&e.kind).and_then(|d| d.weapon.as_ref()) else {
            continue;
        };
        let ac = crate::move_::cell_at(e.pos_x, e.pos_y);
        let owner = e.owner;
        // **只锁定射程内的目标**：守备单位不追击（见 [`engage`] 的 out-of-range 分支），
        // 否则每来一波敌人就被拖走一段，站位会越跑越远。
        let radius = weapon.range;
        let mut best: Option<(i64, EntityId)> = None;
        index.for_each_in_range(ac, radius, |t| {
            if teams.same_team(t.owner, owner) {
                return;
            }
            let dist = (i64::from(ac.x) - i64::from(t.cell.x))
                .abs()
                .max((i64::from(ac.y) - i64::from(t.cell.y)).abs());
            if dist > radius {
                return;
            }
            let better = match best {
                None => true,
                Some((bd, bid)) => dist < bd || (dist == bd && t.id < bid),
            };
            if better {
                best = Some((dist, t.id));
            }
        });
        if let Some((_, tid)) = best {
            if let Some(e) = world.entities.get_mut(&id) {
                e.attack_target = Some(tid);
                // 标记为守备自动目标：只原地开火，不追击。
                e.auto_attack = true;
            }
        }
    }
}

/// 单实体交战步进（模块契约的单实体展开；实体/目标已亡 → 零效果）。
fn engage(
    world: &mut WorldState,
    rules: &Ruleset,
    id: EntityId,
    teams: &TeamAssignment,
    slot_index: &SlotIndex,
    target_index: &TargetIndex,
) -> Option<(EntityId, i64)> {
    // 取交战快照（目标/冷却/武器/位置/是否自动目标）。无武器/条目缺失 = 不能交战
    //（v1：清目标）。
    let (target_id, mut cooldown, weapon, ax, ay, auto) = {
        let Some(e) = world.entities.get(&id) else { return None };
        let Some(target) = e.attack_target else { return None };
        let Some(def) = rules.items.get(&e.kind) else {
            clear_engagement(world, id);
            return None;
        };
        let Some(weapon) = def.weapon.clone() else {
            clear_engagement(world, id);
            return None;
        };
        (target, e.attack_cooldown, weapon, e.pos_x, e.pos_y, e.auto_attack)
    };
    // 目标死亡/丢失 → 解除交战（清攻击目标）。移动中的自动目标只清目标、保留移动。
    let Some(target) = world.entities.get(&target_id) else {
        if auto {
            clear_auto_target(world, id);
        } else {
            clear_engagement(world, id);
        }
        return None;
    };
    let (tx, ty) = (target.pos_x, target.pos_y);

    // 冷却逐 tick 递减（交战中才计；脱离交战冻结）。
    cooldown = cooldown.saturating_sub(1);

    // **射程内最近的敌人**（可以是 ordered target，也可以是路过的敌军）：
    // 先站桩打眼前的，原攻击目标保持不变；打不着了再继续追击原目标。
    let ac = cell_at(ax, ay);
    if let Some((opp, opp_armor)) =
        nearest_target_in_range(world, target_index, id, ac, weapon.range, target_id, teams)
    {
        // 移动中的自动还击：只开火，不站桩、不清移动指令。
        let moving_auto = auto
            && world
                .entities
                .get(&id)
                .map(|e| e.move_target.is_some())
                .unwrap_or(false);
        if !moving_auto {
            hold(world, id);
        }
        let mut shot = None;
        if cooldown == 0 {
            shot = Some((opp, damage_after_armor(weapon.damage, opp_armor)));
            cooldown = weapon.cooldown_ticks;
        }
        if let Some(e) = world.entities.get_mut(&id) {
            e.attack_cooldown = cooldown;
        }
        return shot;
    }

    let tc = cell_at(tx, ty);
    if auto {
        // 守备自动索敌：目标走出射程 → **放弃目标**。移动中的单位保留原移动指令，
        // 空闲守备原地不动；两者都不追击。
        clear_auto_target(world, id);
        if let Some(e) = world.entities.get_mut(&id) {
            e.attack_cooldown = cooldown;
        }
        return None;
    } else {
        // 射程外（有序攻击）：追击——走到**目标外围的槽位**（按 entity id 分配、避占），
        // 而不是所有人挤到目标锚点格（多单位围上去会重叠成一坨）。
        let footprint = rules
            .items
            .get(&target.kind)
            .map(|d| (d.footprint.0 as i32, d.footprint.1 as i32))
            .unwrap_or((1, 1));
        let slot = attack_slot(world, id, tc, footprint, weapon.range, slot_index);
        chase(world, id, slot);
    }
    if let Some(e) = world.entities.get_mut(&id) {
        e.attack_cooldown = cooldown;
    }
    None
}

/// 解除交战：清攻击目标 + 追击移动目标（新腿/到达口径清 leg 进度）。
fn clear_engagement(world: &mut WorldState, id: EntityId) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.attack_target = None;
        e.move_target = None;
        e.move_int.path_param = 0;
        e.auto_attack = false;
    }
}

/// 清「自动索敌」目标，但**保留独立移动指令**（移动中还击用）：
/// 只清 `attack_target` 与 `auto_attack`，不动 `move_target` / 路径进度。
fn clear_auto_target(world: &mut WorldState, id: EntityId) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.attack_target = None;
        e.auto_attack = false;
    }
}

/// 射程内站桩：清追击移动目标（leg 进度清零；积余严格保留）。
fn hold(world: &mut WorldState, id: EntityId) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.move_target = None;
        e.move_int.path_param = 0;
    }
}

/// 攻击槽位：**能开火的外围格**里按 `id` 取一格（单调确定性）。
///
/// 候选 = 与目标锚点切比雪夫距离 ≤ `range`（与 `engage` 的射程判定同口径，
/// 保证到位即能开火）且**不在目标占地内**、可走、未被任何实体占地、未被
/// 更小 id 的实体认领的格。按 `(x, y)` 升序 + `id % len` 起点扫描。
/// 全不可用 → 退回目标锚点格（兜底，不阻塞）。
fn attack_slot(
    world: &WorldState,
    id: EntityId,
    target_cell: protocol::GridPos,
    footprint: (i32, i32),
    range: i64,
    index: &SlotIndex,
) -> protocol::GridPos {
    let r = range.max(1).min(i64::from(i32::MAX)) as i32;
    let (tw, th) = (footprint.0.max(1), footprint.1.max(1));
    let mut ring: Vec<protocol::GridPos> = Vec::new();
    for dy in -r..=(th - 1 + r) {
        for dx in -r..=(tw - 1 + r) {
            if dx.abs().max(dy.abs()) > r {
                continue;
            }
            // 目标占地内的格不给站（否则单位会画在建筑身上）。
            if (0..tw).contains(&dx) && (0..th).contains(&dy) {
                continue;
            }
            let c = protocol::GridPos { x: target_cell.x + dx, y: target_cell.y + dy };
            if walkable(world, &c) && !index.occupied.contains(&(c.x, c.y)) {
                ring.push(c);
            }
        }
    }
    if ring.is_empty() {
        return target_cell;
    }
    // 选**离自己最近**的可站槽位（按「目标方向」的投影/叉积做无方向偏置 tie-break：
    // 点对称地图上镜像单位的槽位也严格镜像），不再用 `id % len` 抽槽——否则
    // 席位间实体 id 奇偶差异会让一侧多绕路，形成系统性战斗座位优势。
    let (sx, sy) = world
        .entities
        .get(&id)
        .map(|e| {
            let c = cell_at(e.pos_x, e.pos_y);
            (i64::from(c.x), i64::from(c.y))
        })
        .unwrap_or((i64::from(target_cell.x), i64::from(target_cell.y)));
    let vx = i64::from(target_cell.x) - sx;
    let vy = i64::from(target_cell.y) - sy;
    ring.sort_by_key(|c| {
        let ux = i64::from(c.x) - sx;
        let uy = i64::from(c.y) - sy;
        let d2 = ux * ux + uy * uy;
        let dot = vx * ux + vy * uy;
        let cross = vx * uy - vy * ux;
        (d2, dot, cross)
    });
    for c in ring.iter() {
        if !index.claimed_by_lower_id(id, c) {
            return c.clone();
        }
    }
    ring[0].clone()
}

fn walkable(world: &WorldState, c: &protocol::GridPos) -> bool {
    if world.map.cells.is_empty() {
        return true;
    }
    if c.x < 0 || c.y < 0 || c.x as u32 >= world.map.w || c.y as u32 >= world.map.h {
        return false;
    }
    world
        .map
        .cells
        .get(c.y as usize * world.map.w as usize + c.x as usize)
        .copied()
        .unwrap_or(0)
        != 0
}

/// 追击：移动目标重设（未变则不动，路径进度继续累计）。
fn chase(world: &mut WorldState, id: EntityId, target_cell: protocol::GridPos) {
    if let Some(e) = world.entities.get_mut(&id) {
        if e.move_target.as_ref() != Some(&target_cell) {
            e.move_target = Some(target_cell);
            e.move_int.path_param = 0;
        }
    }
}

#[cfg(test)]
fn occupied_naive(world: &WorldState, rules: &Ruleset, c: &protocol::GridPos) -> bool {
    world.entities.values().any(|e| {
        let ex = e.pos_x.0.div_euclid(protocol::COORD_SCALE) as i32;
        let ey = e.pos_y.0.div_euclid(protocol::COORD_SCALE) as i32;
        let (fw, fh) = rules
            .items
            .get(&e.kind)
            .map(|d| ((d.footprint.0 as i32).max(1), (d.footprint.1 as i32).max(1)))
            .unwrap_or((1, 1));
        c.x >= ex && c.x < ex + fw && c.y >= ey && c.y < ey + fh
    })
}

#[cfg(test)]
fn claimed_by_lower_id_naive(world: &WorldState, id: EntityId, c: &protocol::GridPos) -> bool {
    world
        .entities
        .values()
        .any(|e| e.id < id && e.move_target.as_ref() == Some(c))
}

/// 旧实现（保留做 PF1 对拍；仅测试编译）。
#[cfg(test)]
fn attack_slot_naive(
    world: &WorldState,
    rules: &Ruleset,
    id: EntityId,
    target_cell: protocol::GridPos,
    footprint: (i32, i32),
    range: i64,
) -> protocol::GridPos {
    let r = range.max(1).min(i64::from(i32::MAX)) as i32;
    let (tw, th) = (footprint.0.max(1), footprint.1.max(1));
    let mut ring: Vec<protocol::GridPos> = Vec::new();
    for dy in -r..=(th - 1 + r) {
        for dx in -r..=(tw - 1 + r) {
            if dx.abs().max(dy.abs()) > r {
                continue;
            }
            if (0..tw).contains(&dx) && (0..th).contains(&dy) {
                continue;
            }
            let c = protocol::GridPos { x: target_cell.x + dx, y: target_cell.y + dy };
            if walkable(world, &c) && !occupied_naive(world, rules, &c) {
                ring.push(c);
            }
        }
    }
    if ring.is_empty() {
        return target_cell;
    }
    let (sx, sy) = world
        .entities
        .get(&id)
        .map(|e| {
            let c = cell_at(e.pos_x, e.pos_y);
            (i64::from(c.x), i64::from(c.y))
        })
        .unwrap_or((i64::from(target_cell.x), i64::from(target_cell.y)));
    let vx = i64::from(target_cell.x) - sx;
    let vy = i64::from(target_cell.y) - sy;
    ring.sort_by_key(|c| {
        let ux = i64::from(c.x) - sx;
        let uy = i64::from(c.y) - sy;
        let d2 = ux * ux + uy * uy;
        let dot = vx * ux + vy * uy;
        let cross = vx * uy - vy * ux;
        (d2, dot, cross)
    });
    for c in ring.iter() {
        if !claimed_by_lower_id_naive(world, id, c) {
            return c.clone();
        }
    }
    ring[0].clone()
}

/// 旧索敌实现（保留做 PF2 对拍；仅测试编译）。
#[cfg(test)]
fn nearest_target_in_range_naive(
    world: &WorldState,
    rules: &Ruleset,
    shooter: EntityId,
    from: protocol::GridPos,
    range: i64,
    ordered: EntityId,
    teams: &TeamAssignment,
) -> Option<(EntityId, i64)> {
    let owner = world.entities.get(&shooter)?.owner;
    let mut best: Option<(i64, u8, EntityId, i64)> = None;
    for e in world.entities.values() {
        if e.id == shooter || (teams.same_team(e.owner, owner) && e.id != ordered) {
            continue;
        }
        let c = cell_at(e.pos_x, e.pos_y);
        let dist = (i64::from(from.x) - i64::from(c.x))
            .abs()
            .max((i64::from(from.y) - i64::from(c.y)).abs());
        if dist > range {
            continue;
        }
        let is_ordered = u8::from(e.id != ordered);
        let better = match best {
            None => true,
            Some((bd, bo, bid, _)) => (dist, is_ordered, e.id) < (bd, bo, bid),
        };
        if better {
            let armor = rules
                .items
                .get(&e.kind)
                .map(|d| d.armor_permille)
                .unwrap_or(DEFAULT_ARMOR_PERMILLE);
            best = Some((dist, is_ordered, e.id, armor));
        }
    }
    best.map(|(_, _, id, armor)| (id, armor))
}

/// 旧自动索敌实现（保留做 PF2 对拍；仅测试编译）。
#[cfg(test)]
fn acquire_targets_naive(
    world: &mut WorldState,
    rules: &Ruleset,
    teams: &TeamAssignment,
) {
    let targets: Vec<(EntityId, PlayerId, protocol::GridPos)> = world
        .entities
        .values()
        .map(|e| (e.id, e.owner, crate::move_::cell_at(e.pos_x, e.pos_y)))
        .collect();
    let ids: Vec<EntityId> = world.entities.keys().copied().collect();
    for id in ids {
        let Some(e) = world.entities.get(&id) else { continue };
        if e.attack_target.is_some() {
            continue;
        }
        let Some(weapon) = rules.items.get(&e.kind).and_then(|d| d.weapon.as_ref()) else {
            continue;
        };
        let ac = crate::move_::cell_at(e.pos_x, e.pos_y);
        let radius = weapon.range;
        let mut best: Option<(i64, EntityId)> = None;
        for (tid, owner, tc) in &targets {
            if teams.same_team(*owner, e.owner) {
                continue;
            }
            let tid = *tid;
            let dist = (i64::from(ac.x) - i64::from(tc.x))
                .abs()
                .max((i64::from(ac.y) - i64::from(tc.y)).abs());
            if dist > radius {
                continue;
            }
            let better = match best {
                None => true,
                Some((bd, bid)) => dist < bd || (dist == bd && tid < bid),
            };
            if better {
                best = Some((dist, tid));
            }
        }
        if let Some((_, tid)) = best {
            if let Some(e) = world.entities.get_mut(&id) {
                e.attack_target = Some(tid);
                e.auto_attack = true;
            }
        }
    }
}

#[cfg(test)]
mod slot_index_tests {
    use super::*;
    use crate::state::{MoveIntegrator, PlayerState};
    use crate::rng::RngState;
    use protocol::{GridPos, ItemId, COORD_SCALE};

    const FIRST_TOML: &str = include_str!("../../../data/factions/first.toml");

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn range(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn world_with(_rules: &Ruleset, seed: u64) -> WorldState {
        let mut lcg = Lcg(seed);
        let n = 8 + lcg.range(20) as usize;
        let mut entities = BTreeMap::new();
        let kinds: [ItemId; 4] = [8, 9, 4, 6];
        for id in 0..n as u64 {
            let kind = kinds[lcg.range(kinds.len() as u64) as usize];
            let gx = lcg.range(30) as i64;
            let gy = lcg.range(30) as i64;
            let mt = if lcg.range(3) == 0 {
                Some(GridPos {
                    x: lcg.range(34) as i32 - 1,
                    y: lcg.range(34) as i32 - 1,
                })
            } else {
                None
            };
            entities.insert(
                id,
                crate::state::Entity {
                    id,
                    owner: (lcg.range(2)) as PlayerId,
                    kind,
                    pos_x: Fixed(gx * COORD_SCALE),
                    pos_y: Fixed(gy * COORD_SCALE),
                    hp: 1000,
                    move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
                    order: None,
                    move_target: mt,
                    attack_target: None,
                    attack_cooldown: 0,
                    auto_attack: false,
                    repairing: false,
                    deploy: None,
                    miner: None,
                },
            );
        }
        let mut players = BTreeMap::new();
        players.insert(0, PlayerState { funds: 1000 });
        players.insert(1, PlayerState { funds: 1000 });
        let mut cells = vec![1u8; 32 * 32];
        // 随机墙：少量不可走格。
        for c in cells.iter_mut() {
            if lcg.range(12) == 0 {
                *c = 0;
            }
        }
        WorldState {
            tick: 0,
            rng: RngState(seed),
            players,
            queues: BTreeMap::new(),
            entities,
            map: crate::state::MapState::new(32, 32, cells, BTreeMap::new()),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: n as u64,
        }
    }

    #[test]
    fn test_slot_index_matches_naive() {
        let rules = Ruleset::from_toml(FIRST_TOML).expect("first.toml");
        for s in 0..30u64 {
            let world = world_with(&rules, 0x51_07 ^ s.wrapping_mul(0x9E37));
            let index = SlotIndex::new(&world, &rules);
            let mut lcg = Lcg(s.wrapping_mul(12345) + 7);
            let ids: Vec<EntityId> = world.entities.keys().copied().collect();
            let footprints = [(1, 1), (2, 2), (3, 2)];
            for &id in &ids {
                for _ in 0..4 {
                    let target = GridPos { x: lcg.range(30) as i32, y: lcg.range(30) as i32 };
                    let footprint = footprints[lcg.range(3) as usize];
                    let range = 1 + lcg.range(4) as i64;
                    let got = attack_slot(&world, id, target, footprint, range, &index);
                    let want = attack_slot_naive(&world, &rules, id, target, footprint, range);
                    assert_eq!(got, want, "seed {s} id {id} target {target:?} fp {footprint:?} r {range}");
                }
            }
        }
    }

    #[test]
    fn test_bucketed_acquire_matches_naive() {
        let rules = Ruleset::from_toml(FIRST_TOML).expect("first.toml");
        let teams = TeamAssignment::ffa(2);
        for s in 0..30u64 {
            let world = world_with(&rules, 0x8A_11 ^ s.wrapping_mul(0xC2B2));
            let index = TargetIndex::new(&world, &rules);
            let mut got = world.clone();
            acquire_targets(&mut got, &rules, &teams, &index);
            let mut want = world.clone();
            acquire_targets_naive(&mut want, &rules, &teams);
            for id in world.entities.keys() {
                let a = &got.entities[id];
                let b = &want.entities[id];
                assert_eq!(
                    (a.attack_target, a.auto_attack),
                    (b.attack_target, b.auto_attack),
                    "acquire seed {s} id {id}"
                );
            }
            let mut lcg = Lcg(s.wrapping_mul(7919) + 3);
            let ids: Vec<EntityId> = world.entities.keys().copied().collect();
            for &rid in &ids {
                let shooter = ids[lcg.range(ids.len() as u64) as usize];
                let from = GridPos { x: lcg.range(32) as i32, y: lcg.range(32) as i32 };
                let range = lcg.range(8) as i64;
                let ordered = ids[lcg.range(ids.len() as u64) as usize];
                let a = nearest_target_in_range(&world, &index, shooter, from, range, ordered, &teams);
                let b = nearest_target_in_range_naive(&world, &rules, shooter, from, range, ordered, &teams);
                assert_eq!(a, b, "nearest seed {s} shooter {shooter} from {from:?} r {range}");
                let _ = rid;
            }
        }
    }

    #[test]
    fn test_bucket_boundary_targets_found() {
        let rules = Ruleset::from_toml(FIRST_TOML).expect("first.toml");
        let mut world = world_with(&rules, 1);
        world.entities.clear();
        world.players.clear();
        world.players.insert(0, PlayerState { funds: 0 });
        world.players.insert(1, PlayerState { funds: 0 });
        let mk = |id, owner, kind, gx, gy| crate::state::Entity {
            id,
            owner,
            kind,
            pos_x: Fixed(gx * COORD_SCALE),
            pos_y: Fixed(gy * COORD_SCALE),
            hp: 1000,
            move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
            order: None,
            move_target: None,
            attack_target: None,
            attack_cooldown: 0,
            auto_attack: false,
            repairing: false,
            deploy: None,
            miner: None,
        };
        // 射手在 (7,7)（桶 0,0），目标恰在桶边界外 1 格 (8,8)（桶 1,1），切比雪夫距 1。
        world.entities.insert(1, mk(1, 0, 8, 7, 7));
        world.entities.insert(2, mk(2, 1, 8, 8, 8));
        // 等距平局：再放一个同距但更大 id 的敌人 (6,7)，应仍选最小 id 2。
        world.entities.insert(3, mk(3, 1, 8, 6, 7));
        let index = TargetIndex::new(&world, &rules);
        let teams = TeamAssignment::ffa(2);
        let got = nearest_target_in_range(&world, &index, 1, GridPos { x: 7, y: 7 }, 1, 99, &teams);
        assert_eq!(got.map(|x| x.0), Some(2), "桶边界外目标应被找到且平局取最小 id");
        let mut w2 = world.clone();
        acquire_targets(&mut w2, &rules, &teams, &index);
        assert_eq!(w2.entities[&1].attack_target, Some(2), "守备自动索敌跨桶找到目标");
    }
}

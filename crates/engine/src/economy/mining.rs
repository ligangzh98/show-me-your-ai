//! 矿车 `MineOre` 自动采集与干预边界（方案 A）（Task 10）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **自动寻矿是引擎默认行为**：[`tick_miners`] 每 tick 在 `step()` **模拟步进阶段**
//!   驱动「就近寻矿 → 逐 tick 采集 → 满载返精炼 → 卸货 `funds += load` → 回矿」
//!   闭环。矿脉储量是权威可变状态（[`MapState::ore_amounts`]）：逐 tick 递减、
//!   **采空即移除键**（「0 = 无矿」）、**不再生**（设计：矿脉储量数据驱动、默认
//!   不再生；再生速率字段预留未实现）。
//! - **干预边界（方案 A，设计写死）**：[`apply_miner_order`] 是唯一入口。显式
//!   `Move`/`Stop` 作用于矿车 → **暂时接管**（`miner_override = true`）、清除自动
//!   工作状态（[`MinerPhase::Idle`] + 无目标矿格），载量保留（物理存在）；
//!   `Mine` → 解除接管**恢复自动**（重新就近寻矿）；`Mine { target }` 语义定案
//!   （决议 2）：`Some(cell)` = 指定矿区（**即使已在自动也重设目标**，直投该矿格）、
//!   `None` = 恢复/继续自动寻矿（已自动时幂等不打断）。**引擎不得拒绝合法移动指令**
//!   （`Move`/`Stop` 恒 `Ok`）；无 `MineOre` 能力的实体对本层**透明**（无副作用
//!   `Ok`）。
//! - **阶段计时占位（Task 14 接管真实移动）**：往返用 [`MinerPhase`] 的
//!   `ticks_left`（占位速度 1 tick/格直线格距）表达，**位置不位移**；测度断言
//!   状态转移与经济结果，不断言位移路径。
//! - **确定性**：多矿车按 `EntityId` 升序处理（[`WorldState::entities`] `BTreeMap`
//!   自然序——竞争同格矿脉小 id 先采，与寻路约束同源 tie-break）；等距寻矿取键序
//!   （`(x, y)` 字典序）最小者；精炼取 owner 名下最近者（等距取最小 `EntityId`）。
//!   无随机、无浮点、不读 RNG（RNG 由 `step()` 独占推进）。
//! - **权威状态**：[`MinerState`]（override 标志/载量/目标矿格/工作阶段）与
//!   [`MapState::ore_amounts`] 均入状态哈希（见 [`crate::hash`]）。

use std::collections::BTreeMap;

use protocol::{CommandKind, EntityId, PlayerId, COORD_SCALE};

use crate::deploy::CmdError;
use crate::ruleset::{ItemDef, Ruleset};
use crate::state::{MinerPhase, MinerState, WorldState};

/// 实体创建时的矿车态初值（不变量 `Some(_)` ⟺ [`ItemDef::mine_ore`] 有值的建立点，
/// 与 [`crate::deploy::initial_deploy_state`] 同构）：无 `MineOre` 能力 → `None`；
/// 有能力 → 空载、[`MinerPhase::Idle`]、无接管（自动默认开）。
pub fn initial_miner_state(def: &ItemDef) -> Option<MinerState> {
    def.mine_ore.as_ref().map(|_| MinerState {
        override_active: false,
        load: 0,
        target_ore: None,
        phase: MinerPhase::Idle,
    })
}

/// 干预边界（方案 A）唯一入口：显式指令作用于矿车的自动采矿状态。
///
/// - `Move`/`Stop` → **暂时接管**：`miner_override = true`、清除自动工作状态
///   （[`MinerPhase::Idle`] + 无目标）；载量保留。`Stop` 同 `Move`。
/// - `Mine`（**语义定案，Task 13 决议 2**）：
///   - `target = Some(cell)` → **指定矿区**：解除接管、目标/阶段重设到该矿格
///     （[`MinerPhase::TravelingToOre`]，行程 = 曼哈顿格距）——**即使已在自动也
///     重设目标**（打断当前循环改投指定矿格）；
///   - `target = None` → **恢复/继续自动寻矿**：被接管者解除接管、复位自动循环
///     （[`MinerPhase::Idle`] 逐 tick 重评就近寻矿）；**已自动时幂等无操作**，
///     不打断当前循环。
/// - 其它指令与 `MineOre` 自动状态无关：无副作用 `Ok`。
/// - 无 `MineOre` 能力的实体对本层**透明**：无副作用 `Ok`（派发由更高层路由）。
/// - **引擎不得拒绝合法移动指令**（方案 A 写死）：`Move`/`Stop` 恒 `Ok`。
pub fn apply_miner_order(
    world: &mut WorldState,
    rules: &Ruleset,
    id: EntityId,
    cmd: &CommandKind,
) -> Result<(), CmdError> {
    let e = world.entities.get(&id).ok_or(CmdError::NoSuchEntity { id })?;
    let is_miner =
        e.miner.is_some() && rules.items.get(&e.kind).map_or(false, |d| d.mine_ore.is_some());
    if !is_miner {
        return Ok(());
    }
    let (px, py) = (grid_of(e.pos_x.0), grid_of(e.pos_y.0));
    let mut st = e.miner.expect("is_miner 已证 Some");
    match cmd {
        CommandKind::Move { .. } | CommandKind::Stop { .. } => {
            // 方案 A：显式指令「暂时接管」→ 退出自动采矿（自动状态清除，载量保留）。
            st.override_active = true;
            st.phase = MinerPhase::Idle;
            st.target_ore = None;
        }
        CommandKind::Mine { target, .. } => match target {
            // 指定矿区（决议 2）：即使已在自动也重设目标——解除接管、直投指定矿格。
            Some(cell) => {
                st.override_active = false;
                st.target_ore = Some((cell.x, cell.y));
                st.phase = MinerPhase::TravelingToOre {
                    ticks_left: grid_dist(px, py, cell.x, cell.y),
                };
            }
            // 恢复/继续自动寻矿：被接管者解除接管复位；已自动者幂等不打断。
            None => {
                if !st.override_active {
                    return Ok(());
                }
                st.override_active = false;
                st.phase = MinerPhase::Idle;
                st.target_ore = None;
            }
        },
        _ => return Ok(()),
    }
    world.entities.get_mut(&id).expect("实体已存在").miner = Some(st);
    Ok(())
}

/// 模拟步进阶段的矿车自动闭环（[`crate::engine::Engine::step`] ② 每 tick 调用）：
/// 就近寻矿 → 采集满载 → 返精炼卸货 `funds += load` → 回矿；矿脉储量逐 tick 递减、
/// 采空即移除。被接管（`override_active`）矿车**冻结**不动。
///
/// 确定性：实体按 `EntityId` 升序处理；等距寻矿取键序（`(x, y)` 字典序）最小；
/// 精炼取 owner 名下最近（等距取最小 `EntityId`）。无随机、无浮点、不读 RNG。
pub fn tick_miners(world: &mut WorldState, rules: &Ruleset) {
    let ids: Vec<EntityId> = world.entities.keys().copied().collect();
    for id in ids {
        tick_miner(world, rules, id);
    }
}

/// 单矿车一 tick（一个动作；状态转移单步，采集至多一次）。
fn tick_miner(world: &mut WorldState, rules: &Ruleset, id: EntityId) {
    // 能力门槛 + 接管冻结：非矿车/被接管者本 tick 完全静止（权威状态零触碰）。
    let (mine_def, owner, px, py, mut st) = {
        let Some(e) = world.entities.get(&id) else { return };
        let Some(def) = rules.items.get(&e.kind) else { return };
        let (Some(mine_def), Some(st)) = (def.mine_ore, e.miner) else { return };
        if st.override_active {
            return;
        }
        (mine_def, e.owner, grid_of(e.pos_x.0), grid_of(e.pos_y.0), st)
    };

    match st.phase {
        MinerPhase::Idle => {
            // 逐 tick 重评：满载找精炼卸货，否则找矿；无处可去 = 停采保持 Idle。
            if st.load >= mine_def.capacity {
                if let Some((_, _, d)) = nearest_refinery(world, rules, owner, px, py) {
                    st.phase = MinerPhase::TravelingToRefinery { ticks_left: d };
                }
            } else if let Some(cell) = nearest_ore(&world.map.ore_amounts, px, py) {
                st.target_ore = Some(cell);
                st.phase = MinerPhase::TravelingToOre {
                    ticks_left: grid_dist(px, py, cell.0, cell.1),
                };
            }
        }
        MinerPhase::TravelingToOre { ticks_left } => {
            st.phase = if ticks_left > 0 {
                MinerPhase::TravelingToOre { ticks_left: ticks_left - 1 }
            } else {
                MinerPhase::Mining
            };
        }
        MinerPhase::Mining => {
            // 目标有效性：被采空/消失 → 重新寻矿；全空 → 停采（Idle 无目标）。
            let left = st
                .target_ore
                .and_then(|c| world.map.ore_amounts.get(&c).copied())
                .unwrap_or(0);
            if left == 0 {
                if let Some(cell) = nearest_ore(&world.map.ore_amounts, px, py) {
                    st.target_ore = Some(cell);
                    st.phase = MinerPhase::TravelingToOre {
                        ticks_left: grid_dist(px, py, cell.0, cell.1),
                    };
                } else {
                    st.target_ore = None;
                    st.phase = MinerPhase::Idle;
                }
            } else {
                let cell = st.target_ore.expect("left > 0 已证有目标");
                let take = mine_def
                    .amount_per_tick
                    .min(mine_def.capacity.saturating_sub(st.load))
                    .min(left);
                st.load += take;
                let mut depleted = false;
                if let Some(a) = world.map.ore_amounts.get_mut(&cell) {
                    *a = a.saturating_sub(take);
                    depleted = *a == 0;
                }
                if depleted {
                    world.map.ore_amounts.remove(&cell); // 采空移除（0 = 无矿）
                }
                if st.load >= mine_def.capacity {
                    if let Some((_, _, d)) = nearest_refinery(world, rules, owner, px, py) {
                        st.phase = MinerPhase::TravelingToRefinery { ticks_left: d };
                    } else {
                        st.phase = MinerPhase::Idle; // 满载无精炼：Idle 逐 tick 重评
                    }
                }
            }
        }
        MinerPhase::TravelingToRefinery { ticks_left } => {
            if ticks_left > 0 {
                st.phase = MinerPhase::TravelingToRefinery { ticks_left: ticks_left - 1 };
            } else {
                // 卸货：1 矿量 = 1 资金（`MONEY_SCALE` = 1 口径）。owner 必在 players
                // 表（开局建立）；缺失属不变量违例，防御性不入账但仍清载（行为确定）。
                if let Some(p) = world.players.get_mut(&owner) {
                    p.funds = p.funds.saturating_add(i64::from(st.load));
                }
                st.load = 0;
                // 回矿。
                if let Some(cell) = nearest_ore(&world.map.ore_amounts, px, py) {
                    st.target_ore = Some(cell);
                    st.phase = MinerPhase::TravelingToOre {
                        ticks_left: grid_dist(px, py, cell.0, cell.1),
                    };
                } else {
                    st.target_ore = None;
                    st.phase = MinerPhase::Idle;
                }
            }
        }
    }
    if let Some(e) = world.entities.get_mut(&id) {
        e.miner = Some(st);
    }
}

/// 最近矿格（[`WorldState::map`] 稀疏储量只存 > 0）：曼哈顿格距最小；
/// 等距取键序（`(x, y)` 字典序，`BTreeMap` 迭代序 + 严格小于）最小者。
fn nearest_ore(ore: &BTreeMap<(i32, i32), u32>, x: i32, y: i32) -> Option<(i32, i32)> {
    let mut best: Option<((i32, i32), u32)> = None;
    for &cell in ore.keys() {
        let d = grid_dist(x, y, cell.0, cell.1);
        if best.map_or(true, |(_, bd)| d < bd) {
            best = Some((cell, d));
        }
    }
    best.map(|(cell, _)| cell)
}

/// owner 名下最近精炼厂（`is_refinery`）锚点格 + 行程 tick；等距取最小 `EntityId`
/// （实体表升序迭代 + 严格小于）。
fn nearest_refinery(
    world: &WorldState,
    rules: &Ruleset,
    owner: PlayerId,
    x: i32,
    y: i32,
) -> Option<(i32, i32, u32)> {
    let mut best: Option<(i32, i32, u32)> = None;
    for e in world.entities.values() {
        if e.owner != owner {
            continue;
        }
        if !rules.items.get(&e.kind).map_or(false, |d| d.is_refinery) {
            continue;
        }
        let (rx, ry) = (grid_of(e.pos_x.0), grid_of(e.pos_y.0));
        let d = grid_dist(x, y, rx, ry);
        if best.map_or(true, |(_, _, bd)| d < bd) {
            best = Some((rx, ry, d));
        }
    }
    best
}

/// 实体定点坐标 → 锚点格（占地矩形左上角格，与 [`crate::map`] / [`crate::deploy`] 同源）。
fn grid_of(v: i64) -> i32 {
    v.div_euclid(COORD_SCALE) as i32
}

/// 曼哈顿格距 = 占位行程 tick（1 tick/格；Task 14 接管真实移动后由移动积分器驱动）。
fn grid_dist(x1: i32, y1: i32, x2: i32, y2: i32) -> u32 {
    let d = (i64::from(x1) - i64::from(x2)).abs() + (i64::from(y1) - i64::from(y2)).abs();
    d.min(i64::from(u32::MAX)) as u32
}

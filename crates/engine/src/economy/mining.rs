//! 矿车 `MineOre` 自动采集与干预边界（方案 A）（Task 10；真实行程版）。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! - **自动寻矿是引擎默认行为**：[`tick_miners`] 每 tick 在 `step()` **模拟步进阶段**
//!   驱动「就近寻矿 → 沿路径走到矿格 → 逐 tick 采集 → 满载沿路径返精炼 →
//!   到达卸货 `funds += load` → 回矿」闭环。矿脉储量是权威可变状态
//!   （[`MapState::ore_amounts`]）：逐 tick 递减、**采空即移除键**（「0 = 无矿」）、
//!   **不再生**（设计：矿脉储量数据驱动、默认不再生；再生速率字段预留未实现）。
//! - **真实行程（本版）**：往返不再用阶段计时占位，而是把目标格写进
//!   [`Entity::move_target`]、由通用移动积分器 [`crate::move_::step_movement`]
//!   沿 [`crate::move_::find_path`] 路径真实推进位置（定点余数积分、到达即停、
//!   **禁浮点**）。矿车只有处于 [`MinerPhase::TravelingToOre`] /
//!   [`MinerPhase::TravelingToRefinery`] 且 `move_target` 有值时被移动系统推进；
//!   [`MinerPhase::Mining`]/[`MinerPhase::Idle`] 不设 `move_target`、位置不动。
//!   （玩家显式 `Move` 接管的矿车由通用移动系统按指令移动——自动状态冻结，
//!   见下。）
//! - **性能策略（写死）**：选目标（Idle 重评 / 满载选精炼 / 采空改投下一矿格）
//!   才做 A* 可达性探测，**每矿车每 tick 至多一次 `find_path`**：移动中的 tick
//!   由移动积分器重算路径（唯一一次），矿车状态机不重复探路；到达/卸货的 tick
//!   先置 [`MinerPhase::Idle`]（或由移动系统清目标），新目标留到下一 tick 的
//!   Idle 重评再选——把选目标探路与移动积分器的探路错开到不同 tick。
//!   正常可达目标只探测最近候选；不可达时才按「距离 → 格坐标字典序」下探候选
//!   （同一选目标动作内，属异常地图/围死场景，非常态每 tick 开销）。
//! - **不可达处理（显式语义）**：目标矿格/精炼厂 `find_path` 返回 `None` →
//!   视为不可用并尝试下一候选；**全部不可达 → [`MinerPhase::Idle`] 且本 tick
//!   不采**（绝不静默远程采集 / 隔着地图扣矿）。指定矿区 `Mine{target:Some}`
//!   不可达时不设移动目标，回到 Idle 由自动逻辑改投可达目标。
//! - **干预边界（方案 A，设计写死）**：[`apply_miner_order`] 是唯一入口。显式
//!   `Move`/`Stop` 作用于矿车 → **暂时接管**（`miner_override = true`）、清除自动
//!   工作状态（[`MinerPhase::Idle`] + 无目标矿格/精炼厂 + 无移动目标），载量保留
//!   （物理存在）；`Mine` → 解除接管**恢复自动**（重新就近寻矿）；`Mine { target }`
//!   语义定案（决议 2）：`Some(cell)` = 指定矿区（**即使已在自动也重设目标**，
//!   走路径前往该矿格）、`None` = 恢复/继续自动寻矿（已自动时幂等不打断）。
//!   **引擎不得拒绝合法移动指令**（`Move`/`Stop` 恒 `Ok`）；无 `MineOre` 能力的
//!   实体对本层**透明**（无副作用 `Ok`）。
//! - **多矿车分工**：自动选矿时优先选**没有被同席位其他矿车认领**的矿格，
//!   避免两台矿车永远挤在同一个最近矿格互相等；全部被认领/不可达才回退到全体
//!   候选。手动 `Mine{target}` 指定的矿区不受影响（卸货后仍回同一格）。
//! - **确定性**：多矿车按 `EntityId` 升序处理（[`WorldState::entities`] `BTreeMap`
//!   自然序——竞争同格矿脉小 id 先采，与寻路约束同源 tie-break）；等距寻矿取键序
//!   （`(x, y)` 字典序）最小者；精炼取 owner 名下最近者（等距取最小 `EntityId`）。
//!   路径由既有 `find_path`（固定邻居序、整数代价、稳定 tie-break）决定；位置推进
//!   由既有 `step_movement` 余数积分与跨格单一谓词决定。无随机、无浮点、不读 RNG。
//! - **权威状态**：[`MinerState`]（override 标志/载量/目标矿格/目标精炼厂/工作阶段）
//!   与 [`MapState::ore_amounts`] 均入状态哈希（见 [`crate::hash`]）。

use protocol::{CommandKind, EntityId, GridPos, PlayerId, COORD_SCALE};

use crate::deploy::CmdError;
use crate::move_::{building_cells, cell_at, find_path_blocked};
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
        target_refinery: None,
        phase: MinerPhase::Idle,
    })
}

/// 干预边界（方案 A）唯一入口：显式指令作用于矿车的自动采矿状态。
///
/// - `Move`/`Stop` → **暂时接管**：`miner_override = true`、清除自动工作状态
///   （[`MinerPhase::Idle`] + 无目标矿格/精炼厂）；载量保留。`Stop` 同 `Move`。
/// - `Mine`（**语义定案，Task 13 决议 2**）：
///   - `target = Some(cell)` → **指定矿区**：解除接管、目标矿格 = 该格并走路径
///     前往（[`MinerPhase::TravelingToOre`]）——**即使已在自动也重设目标**
///     （打断当前循环改投指定矿格）；不可达 = 不设移动目标、回 Idle。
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
    // 显式指定矿区的行程目标（可达时写入 move_target）；其它臂保持 None。
    let mut travel_to: Option<GridPos> = None;
    match cmd {
        CommandKind::Move { .. } | CommandKind::Stop { .. } => {
            // 方案 A：显式指令「暂时接管」→ 退出自动采矿（自动状态清除，载量保留）。
            // `Move` 的移动目标由 `apply_command` 通用接线写入；`Stop` 由它清空。
            st.override_active = true;
            st.phase = MinerPhase::Idle;
            st.target_ore = None;
            st.target_refinery = None;
        }
        CommandKind::Mine { target, .. } => match target {
            // 指定矿区（决议 2）：即使已在自动也重设目标——解除接管、直投指定矿格。
            Some(cell) => {
                st.override_active = false;
                st.target_refinery = None;
                st.phase = MinerPhase::Idle;
                let from = GridPos { x: px, y: py };
                let blocked = building_cells(world, rules);
                if find_path_blocked(&world.map, from, cell.clone(), &blocked).is_some() {
                    st.target_ore = Some((cell.x, cell.y));
                    st.phase = MinerPhase::TravelingToOre;
                    travel_to = Some(cell.clone());
                } else {
                    // 不可达：不设目标（不静默远程采集），自动逻辑下一 tick 改投可达格。
                    st.target_ore = None;
                }
            }
            // 恢复/继续自动寻矿：被接管者解除接管复位；已自动者幂等不打断。
            None => {
                if !st.override_active {
                    return Ok(());
                }
                st.override_active = false;
                st.phase = MinerPhase::Idle;
                st.target_ore = None;
                st.target_refinery = None;
            }
        },
        _ => return Ok(()),
    }
    if let Some(e) = world.entities.get_mut(&id) {
        e.miner = Some(st);
        if let CommandKind::Mine { .. } = cmd {
            // Mine 不沿用任何旧移动 leg：恢复自动/指定矿区都以本臂写的状态为准。
            e.move_target = travel_to;
            e.move_int.path_param = 0;
            e.attack_target = None;
        }
    }
    Ok(())
}

/// 模拟步进阶段的矿车自动闭环（[`crate::engine::Engine::step`] ② 每 tick 调用）：
/// 就近寻矿 → 走路径前往 → 采集满载 → 走路径返精炼卸货 `funds += load` → 回矿；
/// 矿脉储量逐 tick 递减、采空即移除。被接管（`override_active`）矿车**冻结**不动。
///
/// 确定性：实体按 `EntityId` 升序处理；等距寻矿取键序（`(x, y)` 字典序）最小；
/// 精炼取 owner 名下最近（等距取最小 `EntityId`）。位置推进（`step_movement`）
/// 在同一 tick 内**先于**本函数，因此到达判定读到的已是本 tick 推进后的位置。
pub fn tick_miners(world: &mut WorldState, rules: &Ruleset) {
    let ids: Vec<EntityId> = world.entities.keys().copied().collect();
    for id in ids {
        tick_miner(world, rules, id);
    }
}

/// 单矿车一 tick（一个动作；状态转移单步，采集至多一次）。
fn tick_miner(world: &mut WorldState, rules: &Ruleset, id: EntityId) {
    // 能力门槛 + 接管冻结：非矿车/被接管者本 tick 完全静止（权威状态零触碰）。
    let (mine_def, owner, cur, mut st, move_target) = {
        let Some(e) = world.entities.get(&id) else { return };
        let Some(def) = rules.items.get(&e.kind) else { return };
        let (Some(mine_def), Some(st)) = (def.mine_ore, e.miner) else { return };
        if st.override_active {
            return;
        }
        (mine_def, e.owner, cell_at(e.pos_x, e.pos_y), st, e.move_target.clone())
    };

    match st.phase {
        MinerPhase::Idle => {
            // 逐 tick 重评：满载找精炼卸货，否则找矿；无处可去 = 停采保持 Idle。
            let plan = if st.load >= mine_def.capacity {
                select_refinery(world, rules, owner, cur).map(Plan::Refinery)
            } else {
                // **回到上次的矿格**：玩家用 `Mine{target}` 指定的矿区、或自动选中的
                // 同一矿脉，卸货后要回去继续采（不是每次重新选最近的矿）。采空/不可达
                // 才丢掉旧目标重选。
                let blocked = building_cells(world, rules);
                let keep = st.target_ore.filter(|c| {
                    world.map.ore_amounts.get(c).copied().unwrap_or(0) > 0
                        && find_path_blocked(&world.map, cur.clone(), GridPos { x: c.0, y: c.1 }, &blocked)
                            .is_some()
                });
                if let Some(c) = keep {
                    Some(Plan::Ore(c))
                } else {
                    st.target_ore = None;
                    select_ore(world, rules, id, owner, cur).map(Plan::Ore)
                }
            };
            match plan {
                Some(Plan::Refinery((refinery, cell))) => {
                    st.target_refinery = Some(refinery);
                    // 保留 `target_ore`：卸完货要回**同一矿格**继续采（含玩家指定矿区）。
                    st.phase = MinerPhase::TravelingToRefinery;
                    write_travel(world, id, cell);
                }
                Some(Plan::Ore(cell)) => {
                    st.target_ore = Some(cell);
                    st.target_refinery = None;
                    st.phase = MinerPhase::TravelingToOre;
                    write_travel(world, id, GridPos { x: cell.0, y: cell.1 });
                }
                None => {
                    // 无（可达）矿/精炼：保持 Idle、本 tick 不采——绝不远程采集。
                    st.target_ore = None;
                    st.target_refinery = None;
                    write_stop(world, id);
                }
            }
        }
        MinerPhase::TravelingToOre => match st.target_ore {
            None => {
                st.phase = MinerPhase::Idle;
                write_stop(world, id);
            }
            Some(cell) => {
                if world.map.ore_amounts.get(&cell).copied().unwrap_or(0) == 0 {
                    // 矿格被采空/消失：清 leg、回 Idle（下一 tick 重评选下一矿格，
                    // 把 A* 探测与移动积分器的重算错开到不同 tick）。
                    st.target_ore = None;
                    st.phase = MinerPhase::Idle;
                    write_stop(world, id);
                } else if cur == (GridPos { x: cell.0, y: cell.1 }) && move_target.is_none() {
                    // 位置落在目标格（移动系统到达锚点即清 move_target）→ 开采。
                    st.phase = MinerPhase::Mining;
                }
                // 否则：移动中（step_movement 已推进本 tick），状态不动。
            }
        },
        MinerPhase::Mining => {
            // 目标有效性：被采空/消失 → 立即改投下一矿格；全空 → 停采（Idle 无目标）。
            let left = st
                .target_ore
                .and_then(|c| world.map.ore_amounts.get(&c).copied())
                .unwrap_or(0);
            if left == 0 {
                match select_ore(world, rules, id, owner, cur) {
                    Some(cell) => {
                        st.target_ore = Some(cell);
                        st.phase = MinerPhase::TravelingToOre;
                        write_travel(world, id, GridPos { x: cell.0, y: cell.1 });
                    }
                    None => {
                        st.target_ore = None;
                        st.phase = MinerPhase::Idle;
                        write_stop(world, id);
                    }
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
                    // 满载：立即就近选精炼厂（本 tick 移动系统未推进本矿车 = 本
                    // tick 唯一一次 A*）；无可达精炼 → Idle 逐 tick 重评。
                    match select_refinery(world, rules, owner, cur) {
                        Some((refinery, rc)) => {
                            st.target_refinery = Some(refinery);
                            st.phase = MinerPhase::TravelingToRefinery;
                            write_travel(world, id, rc);
                        }
                        None => {
                            st.target_refinery = None;
                            st.phase = MinerPhase::Idle;
                        }
                    }
                } else if depleted {
                    // 采空但未满载：立即改投下一矿格（同上，本 tick 无移动推进）。
                    match select_ore(world, rules, id, owner, cur) {
                        Some(next) => {
                            st.target_ore = Some(next);
                            st.phase = MinerPhase::TravelingToOre;
                            write_travel(world, id, GridPos { x: next.0, y: next.1 });
                        }
                        None => {
                            st.target_ore = None;
                            st.phase = MinerPhase::Idle;
                        }
                    }
                }
            }
        }
        MinerPhase::TravelingToRefinery => {
            // 目标精炼厂有效性：消失/被毁/条目不再 is_refinery → 回 Idle 重评。
            let refinery_cell = st.target_refinery.and_then(|rid| {
                world.entities.get(&rid).and_then(|e| {
                    rules
                        .items
                        .get(&e.kind)
                        .filter(|d| d.is_refinery)
                        .map(|d| (rid, entry_cell(e, d, &world.map)))
                })
            });
            match refinery_cell {
                None => {
                    st.target_refinery = None;
                    st.phase = MinerPhase::Idle;
                    write_stop(world, id);
                }
                Some((_, cell)) => {
                    if cur == cell && move_target.is_none() {
                        // 到达卸货：1 矿量 = 1 资金（`MONEY_SCALE` = 1 口径）。owner 必在
                        // players 表（开局建立）；缺失属不变量违例，防御性不入账但仍清载。
                        if let Some(p) = world.players.get_mut(&owner) {
                            p.funds = p.funds.saturating_add(i64::from(st.load));
                        }
                        st.load = 0;
                        st.target_refinery = None;
                        // 回矿留到下一 tick 的 Idle 重评（本 tick 移动系统刚做过 A*）。
                        st.phase = MinerPhase::Idle;
                    }
                }
            }
        }
    }
    if let Some(e) = world.entities.get_mut(&id) {
        e.miner = Some(st);
    }
}

/// 选目标动作（仅用于本模块内部分派）。
enum Plan {
    Ore((i32, i32)),
    Refinery((EntityId, GridPos)),
}

/// 写移动 leg（新 leg：清 `path_param`、积余保留——与 `apply_command::Move` 同口径）。
fn write_travel(world: &mut WorldState, id: EntityId, to: GridPos) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.move_target = Some(to);
        e.move_int.path_param = 0;
    }
}

/// 清移动目标与 leg 进度（自动状态的 Idle/停采 = 位置不动）。
fn write_stop(world: &mut WorldState, id: EntityId) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.move_target = None;
        e.move_int.path_param = 0;
    }
}

/// 就近**可达**矿格（[`WorldState::map`] 稀疏储量只存 > 0）：按
/// `(曼哈顿格距, (x, y) 字典序)` 升序逐候选 `find_path` 探测，首个可达者胜出。
/// 全部不可达 → `None`（调用方停采，不远程采集）。
fn select_ore(
    world: &WorldState,
    rules: &Ruleset,
    by: EntityId,
    owner: PlayerId,
    from: GridPos,
) -> Option<(i32, i32)> {
    let mut candidates: Vec<((i32, i32), u32)> = world
        .map
        .ore_amounts
        .keys()
        .map(|&cell| (cell, grid_dist(from.x, from.y, cell.0, cell.1)))
        .collect();
    // 确定性：距离优先，等距按格坐标字典序（与旧 `nearest_ore` 同 tie-break）。
    candidates.sort_by_key(|&(cell, d)| (d, cell.0, cell.1));
    let ordered: Vec<(i32, i32)> = candidates.into_iter().map(|(cell, _)| cell).collect();
    // 多矿车分工：先用「没有其他同席位矿车认领」的矿格，避免两台矿车永远挤在
    // 同一个最近矿格（一台等另一台采完，经济白掉一半）；全被认领才退回全体候选。
    let taken: std::collections::BTreeSet<(i32, i32)> = world
        .entities
        .values()
        .filter(|e| e.id != by && e.owner == owner)
        .filter_map(|e| e.miner.as_ref().and_then(|st| st.target_ore))
        .collect();
    let blocked = building_cells(world, rules);
    let reachable = |cell: &(i32, i32)| {
        find_path_blocked(
            &world.map,
            from.clone(),
            GridPos { x: cell.0, y: cell.1 },
            &blocked,
        )
        .is_some()
    };
    ordered
        .iter()
        .find(|cell| !taken.contains(*cell) && reachable(cell))
        .copied()
        .or_else(|| ordered.iter().find(|cell| reachable(cell)).copied())
}

/// owner 名下最近**可达**精炼厂（`is_refinery`）：按
/// `(曼哈顿格距, EntityId)` 升序逐候选 `find_path` 探测，首个可达者胜出。
/// 等距取最小 `EntityId`（实体表升序迭代）。全部不可达 → `None`。
fn select_refinery(
    world: &WorldState,
    rules: &Ruleset,
    owner: PlayerId,
    from: GridPos,
) -> Option<(EntityId, GridPos)> {
    let mut candidates: Vec<(u32, EntityId, GridPos)> = Vec::new();
    for e in world.entities.values() {
        if e.owner != owner {
            continue;
        }
        let Some(def) = rules.items.get(&e.kind) else { continue };
        if !def.is_refinery {
            continue;
        }
        let cell = entry_cell(e, def, &world.map);
        let d = grid_dist(from.x, from.y, cell.x, cell.y);
        candidates.push((d, e.id, cell));
    }
    candidates.sort_by_key(|&(d, id, _)| (d, id));
    let blocked = building_cells(world, rules);
    candidates
        .into_iter()
        .map(|(_, id, cell)| (id, cell))
        .find(|(_, cell)| {
            find_path_blocked(&world.map, from.clone(), cell.clone(), &blocked).is_some()
        })
}

/// 建筑「卸货入口格」：占地矩形内**最靠近地图中心**的格（×2 比较避免浮点）。
/// 用锚点左上角格会导致 3×2 精炼厂在镜像地图上距离/寻路差 1–2 格（一侧贴矿、
/// 一侧远矿 → 明显经济座位优势）；取靠中心的入口格在点对称地图上互为镜像。
/// `map.w`/`map.h` 为 0 的夹具退化为锚点格。
fn entry_cell(e: &crate::state::Entity, def: &ItemDef, map: &crate::state::MapState) -> GridPos {
    let x0 = grid_of(e.pos_x.0);
    let y0 = grid_of(e.pos_y.0);
    let fw = def.footprint.0.max(1) as i32;
    let fh = def.footprint.1.max(1) as i32;
    if map.w == 0 || map.h == 0 {
        return GridPos { x: x0, y: y0 };
    }
    let cx2 = i64::from(map.w) - 1;
    let cy2 = i64::from(map.h) - 1;
    let pick = |base: i32, len: i32, c2: i64| -> i32 {
        let mut best = base;
        let mut best_d = i64::MAX;
        for off in 0..len {
            let v = base + off;
            let d = (2 * i64::from(v) - c2).abs();
            if d < best_d {
                best_d = d;
                best = v;
            }
        }
        best
    };
    GridPos { x: pick(x0, fw, cx2), y: pick(y0, fh, cy2) }
}

/// 实体定点坐标 → 锚点格（占地矩形左上角格，与 [`crate::map`] / [`crate::deploy`] 同源）。
fn grid_of(v: i64) -> i32 {
    v.div_euclid(COORD_SCALE) as i32
}

/// 曼哈顿格距（候选排序键；实际行程由寻路 + 移动积分器决定）。
fn grid_dist(x1: i32, y1: i32, x2: i32, y2: i32) -> u32 {
    let d = (i64::from(x1) - i64::from(x2)).abs() + (i64::from(y1) - i64::from(y2)).abs();
    d.min(i64::from(u32::MAX)) as u32
}

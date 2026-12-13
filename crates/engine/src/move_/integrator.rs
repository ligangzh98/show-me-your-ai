//! 移动积分器（Task 14）：`Move` 目标的逐 tick 定点推进。
//!
//! # 语义契约（规则变更 = 确定性破坏性变更）
//!
//! 每 tick 对每个带 [`Entity::move_target`] 的实体（按 `EntityId` 升序，独立积分）：
//!
//! 1. **取格/跨格唯一确定性谓词** = [`cell_at`]（`pos.0 / COORD_SCALE` 地板取格，
//!    与 [`crate::map`] footprint 锚点口径一致；**禁缓存判定位、禁各实现自行
//!    择 tick**）。移动**连续推进不贴格**（渲染插值用）。
//! 2. **到达停**：pos 精确抵达目标格锚点（`to.x·COORD_SCALE`，格锚点 = 格坐标
//!    × `COORD_SCALE`，同 [`crate::map`]）→ 清 [`Entity::move_target`]、
//!    清 leg 进度 `path_param`；**积余 `remainder` 严格保留**（丢 = 回放分叉）。
//! 3. 沿 [`crate::move_::find_path`] 结果推进：路点序列 = 路径第 2 格起的格锚点
//!    （`path.len() == 1`（已在目标格内）时 = 目标锚点）；每 tick 不可达
//!    （`find_path` = `None`）→ 原地不动、目标保留（下 tick 重算）。
//! 4. **每 tick 位移**（`pos += mul_trunc(speed, dt)` 的余数进
//!    [`MoveIntegrator::remainder`]）：`dt` = 1 tick；方向因子 `unit` =
//!    [`DIAG_UNIT_FACTOR`]（对角，≈ 1/√2）或 `COORD_SCALE`（正交）；
//!    `acc = speed·unit + remainder`（亚单位 = 1/`COORD_SCALE` 定点单位）、
//!    `delta = trunc(acc/COORD_SCALE)`、`remainder = acc − delta·COORD_SCALE` 逐 tick 结转
//!    ——**小增量吞零**（对角每轴乘积截断为 0）由积余累积解决，最小可动速度
//!    单测钉死。`unit` 按 tick **首推进方向**取值，tick 内多段推进共用同一
//!    `delta`（现实速度下罕见，写死）。
//! 5. **推进消费**：逐路点每轴独立钳制（`step = min(剩余 delta, |剩余距离|)`，
//!    符号随方向；trunc 奇对称由 magnitude + 符号后乘保证）；实际消费量 =
//!    `max(|step_x|, |step_y|)`；到达路点取下一个（同 tick 内可多段）。
//!    **到达目标后多余预算**按亚单位并入 `remainder`（不丢）。
//! 6. `path_param`：本 leg 沿路径累计消费的推进量（定点单位；到达清零）。
//!
//! 权威数值禁浮点；坐标一律 `i64` 算术（位置更新走 [`Fixed::add_sat`] /
//! [`Fixed::sub_sat`] 饱和口径，Task 2）。本模块是**纯运动学**：只按
//! [`Entity::move_target`] 推进，不读/写 [`MinerState`]；矿车自动行程由
//! [`crate::economy::mining::tick_miners`] 在 `TravelingTo*` 阶段把目标格写进
//! `move_target`（到达由本模块清目标、矿车状态机在**同一 tick 的稍后**读位置判到达）。

use protocol::{Fixed, GridPos, COORD_SCALE};

use crate::ruleset::Ruleset;
use crate::state::{MoveIntegrator, WorldState};

/// 对角方向因子（Q10 ≈ 1/√2：724/1024 = 0.70703125，真值 0.70710678）。
/// 对角步每轴推进 = `mul_trunc(speed, DIAG_UNIT_FACTOR)` 量级；写死常量。
pub const DIAG_UNIT_FACTOR: i64 = 724;

/// 跨格/取格**单一确定性谓词**：`pos.0 / COORD_SCALE` 地板取格（`div_euclid`，
/// 与 [`crate::map`] 锚点口径一致；负坐标同规）。
pub fn cell_at(pos_x: Fixed, pos_y: Fixed) -> GridPos {
    GridPos {
        x: pos_x.0.div_euclid(COORD_SCALE) as i32,
        y: pos_y.0.div_euclid(COORD_SCALE) as i32,
    }
}

/// 逐 tick 移动步进（模拟步进阶段调用；语义契约见模块文档）。
pub fn step_movement(world: &mut WorldState, rules: &Ruleset) {
    // 按 EntityId 升序（BTreeMap 键序）逐实体独立积分——顺序写死。
    let ids: Vec<u64> = world
        .entities
        .values()
        .filter(|e| e.move_target.is_some())
        .map(|e| e.id)
        .collect();
    // 本 tick 的建筑占地（静态障碍）：每 tick 重算一次，所有单位共用。
    let blocked = crate::move_::path::building_cells(world, rules);
    for id in ids {
        step_entity(world, rules, id, &blocked);
    }
}

/// 单实体推进（不可达/0 速/无规则条目 = 零效果）。
fn step_entity(
    world: &mut WorldState,
    rules: &Ruleset,
    id: u64,
    blocked: &std::collections::BTreeSet<(i32, i32)>,
) {
    let (speed, target, mut px, mut py, mut remainder, mut path_param) = {
        let e = &world.entities[&id];
        let Some(target) = e.move_target.clone() else { return };
        let Some(def) = rules.items.get(&e.kind) else { return };
        if def.speed <= 0 {
            return; // 0 速 = 不可动（建筑/静止）：目标保留、零效果
        }
        (def.speed, target, e.pos_x.0, e.pos_y.0, e.move_int.remainder.0, e.move_int.path_param)
    };

    // 目标格锚点（格坐标 × COORD_SCALE，同 map.rs 锚点口径）。
    let (tx, ty) = (i64::from(target.x) * COORD_SCALE, i64::from(target.y) * COORD_SCALE);
    if px == tx && py == ty {
        arrive(world, id);
        return;
    }

    // 路点序列 = find_path 结果第 2 格起的锚点（已在目标格内时 = 目标锚点）。
    let cur = cell_at(Fixed(px), Fixed(py));
    let wlist: Vec<(i64, i64)> = match crate::move_::path::find_path_blocked(&world.map, cur, target, blocked) {
        None => return, // 不可达：原地不动、目标保留（每 tick 重算）
        Some(p) if p.len() >= 2 => p[1..]
            .iter()
            .map(|g| (i64::from(g.x) * COORD_SCALE, i64::from(g.y) * COORD_SCALE))
            .collect(),
        Some(_) => vec![(tx, ty)],
    };

    // 已在首路点（pos == 路点锚点）：跳过（消费 0）。
    let mut widx = 0;
    while widx < wlist.len() && (px, py) == wlist[widx] {
        widx += 1;
    }
    if widx >= wlist.len() {
        // 路点耗尽仍非目标（防御分支）：不动。
        return;
    }

    // 每 tick 位移：acc = speed·unit + remainder（亚单位）；delta = trunc(acc/COORD_SCALE)；
    // 截断余数进 remainder（小增量吞零由此解决）。unit 按首推进方向取值。
    let (wx, wy) = wlist[widx];
    let (dx, dy) = ((wx - px).signum(), (wy - py).signum());
    let unit = if dx != 0 && dy != 0 { DIAG_UNIT_FACTOR } else { COORD_SCALE };
    let acc = i128::from(speed) * i128::from(unit) + i128::from(remainder);
    let delta = acc / i128::from(COORD_SCALE); // ≥ 0（speed/remainder 非负），trunc = floor
    remainder = (acc - delta * i128::from(COORD_SCALE)) as i64;
    let mut left = delta.min(i64::MAX as i128) as i64; // 本 tick 剩余推进量（magnitude）

    while left > 0 {
        let (wx, wy) = wlist[widx];
        let (rx, ry) = (wx - px, wy - py);
        if rx == 0 && ry == 0 {
            widx += 1;
            if widx >= wlist.len() {
                break;
            }
            continue;
        }
        // 每轴独立钳制推进（符号后乘 = trunc 奇对称口径）。
        let sx = rx.signum() * left.min(rx.abs());
        let sy = ry.signum() * left.min(ry.abs());
        px = Fixed(px).add_sat(Fixed(sx)).0;
        py = Fixed(py).add_sat(Fixed(sy)).0;
        let consumed = sx.abs().max(sy.abs());
        left -= consumed;
        path_param = path_param.saturating_add(consumed as u64);
        if (px, py) == (tx, ty) {
            break; // 到达即停（多余推进量收尾入积余）
        }
        if (px, py) == (wx, wy) {
            widx += 1; // 抵达路点；同 tick 剩余推进量继续下一段
            if widx >= wlist.len() {
                break;
            }
        }
    }

    if px == tx && py == ty {
        // 到达：多余推进预算按亚单位并入 remainder（不丢），清 leg 进度、清目标。
        remainder = remainder.saturating_add((left * COORD_SCALE) as i64);
        write_integrator(world, id, px, py, 0, remainder);
        set_move_target_none(world, id);
        return;
    }
    write_integrator(world, id, px, py, path_param, remainder);
}

/// 到达：清移动目标、清 leg 进度；积余在 [`step_entity`] 写回后保留。
fn arrive(world: &mut WorldState, id: u64) {
    set_move_target_none(world, id);
    if let Some(e) = world.entities.get_mut(&id) {
        e.move_int.path_param = 0;
    }
}

fn set_move_target_none(world: &mut WorldState, id: u64) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.move_target = None;
    }
}

fn write_integrator(world: &mut WorldState, id: u64, px: i64, py: i64, path_param: u64, remainder: i64) {
    if let Some(e) = world.entities.get_mut(&id) {
        e.pos_x = Fixed(px);
        e.pos_y = Fixed(py);
        e.move_int = MoveIntegrator { path_param, remainder: Fixed(remainder) };
    }
}

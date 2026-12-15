//! 确定性网格 A* 寻路（Task 14）。
//!
//! # 语义契约（确定性关键路径，设计「确定性寻路」写死）
//!
//! - **代价整数**：正交步 [`COST_ORTHO`] = 1024、对角步 [`COST_DIAG`] = 1448
//!   （1024·√2 的整数近似；与移动积分器推进量同一口径）；启发式 = **整数
//!   octile**（`1024·max(dx,dy) + 424·min(dx,dy)`，可容许且一致）——
//!   **禁浮点启发式**。
//! - **邻居展开固定 8 序** = [`NEIGHBOR_ORDER`]（E, SE, S, SW, W, NW, N, NE）。
//! - **等代价 tie-break 写死**：父节点取**最小方向枚举序**（松弛规则：严格
//!   更优 g 必换；等 g 时仅当方向枚举序更小才换）；open 集弹出序 = `(f, h, y, x)`
//!   全序（无「不稳定堆序」）；等代价波前全部展开（弹出 `f > g_goal` 才停），
//!   保证 tie-break 落在全部等价前驱上。**多实体寻路竞争（最小 `EntityId`）
//!   本任务不适用**——单实体 `(起点, 终点)` 查询，写死留档。
//! - **禁切角**：对角通行要求两个正交相邻格均可走（单位不穿墙缝）。
//! - 可走判定只读 [`MapState::cells`]（0 = 不可走、非 0 = 可走；空 `cells` =
//!   无界全可走，测试夹具口径；`w`/`h` > 0 时按行主序 `y*w+x` 索引、界外不可走）。
//! - 返回值 = **完整格路径（含起点与终点）**；`from == to` → `Some(vec![from])`；
//!   起点/终点不可走或越界、不可达 → `None`。

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use protocol::GridPos;

use crate::state::MapState;

/// 正交步代价（定点单位；1 格）。
pub const COST_ORTHO: u64 = 1024;
/// 对角步代价（定点单位；≈ √2 格，1024·√2 = 1448.15 → 1448）。
pub const COST_DIAG: u64 = 1448;

/// 邻居展开**固定 8 序**（写死）：E, SE, S, SW, W, NW, N, NE。
/// 序号即 tie-break 的「方向枚举序」。y 轴向南为正（与行主序一致）。
pub const NEIGHBOR_ORDER: [(i32, i32); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];

/// 可走判定（`cells` 语义见 [`MapState::cells`]；空 `cells` = 无界全可走）。
pub(crate) fn walkable(map: &MapState, x: i32, y: i32) -> bool {
    if map.cells.is_empty() {
        return true;
    }
    if x < 0 || y < 0 || x >= map.w as i32 || y >= map.h as i32 {
        return false;
    }
    let idx = (y as u32 * map.w + x as u32) as usize;
    map.cells.get(idx).map_or(false, |&c| c != 0)
}

/// 整数 octile 启发式（禁浮点）：`COST_ORTHO·max + (COST_DIAG − COST_ORTHO)·min`。
fn heuristic(x: i32, y: i32, to: &GridPos) -> u64 {
    let dx = (to.x - x).unsigned_abs() as u64;
    let dy = (to.y - y).unsigned_abs() as u64;
    let (max, min) = if dx > dy { (dx, dy) } else { (dy, dx) };
    COST_ORTHO * max + (COST_DIAG - COST_ORTHO) * min
}

/// 建筑占地格（**静态障碍**：单位不能穿建筑）。不含单位——v1 没有单位间碰撞。
pub fn building_cells(world: &crate::state::WorldState, rules: &crate::ruleset::Ruleset) -> BTreeSet<(i32, i32)> {
    let mut set: BTreeSet<(i32, i32)> = BTreeSet::new();
    for e in world.entities.values() {
        let Some(def) = rules.items.get(&e.kind) else { continue };
        if def.category != crate::ruleset::ItemCategory::Building {
            continue;
        }
        let x0 = e.pos_x.0.div_euclid(protocol::COORD_SCALE) as i32;
        let y0 = e.pos_y.0.div_euclid(protocol::COORD_SCALE) as i32;
        // R2b：精炼厂除卸货入口格（最靠地图中心的足迹格）外阻挡通行。
        let entry = if def.is_refinery {
            let c = crate::economy::mining::entry_cell(e, def, &world.map);
            Some((c.x, c.y))
        } else {
            None
        };
        for dy in 0..def.footprint.1.max(1) as i32 {
            for dx in 0..def.footprint.0.max(1) as i32 {
                let cell = (x0 + dx, y0 + dy);
                if Some(cell) == entry {
                    continue;
                }
                set.insert(cell);
            }
        }
    }
    set
}

/// 网格 A* 寻路（语义契约见模块文档）。
pub fn find_path(map: &MapState, from: GridPos, to: GridPos) -> Option<Vec<GridPos>> {
    find_path_blocked(map, from, to, &BTreeSet::new())
}

/// 带**额外障碍**的 A*：`blocked` 里的格不可走（建筑占地）。
/// 起点豁免（单位可能因建筑盖上来而站在障碍里——允许它走出来）；终点不豁免。
pub fn find_path_blocked(
    map: &MapState,
    from: GridPos,
    to: GridPos,
    blocked: &BTreeSet<(i32, i32)>,
) -> Option<Vec<GridPos>> {
    if from == to {
        return Some(vec![from]);
    }
    let passable = |x: i32, y: i32| walkable(map, x, y) && !blocked.contains(&(x, y));
    if !walkable(map, from.x, from.y) || !passable(to.x, to.y) {
        return None;
    }

    // open 集弹出序 = (f, h, y, x) 全序（写死；Reverse = 最小者先出）。
    let mut open: BinaryHeap<Reverse<(u64, u64, i32, i32)>> = BinaryHeap::new();
    // g：最优代价；came：父节点；came_dir：父边方向枚举序（tie-break 用）。
    let mut g: BTreeMap<(i32, i32), u64> = BTreeMap::new();
    let mut came: BTreeMap<(i32, i32), (i32, i32)> = BTreeMap::new();
    let mut came_dir: BTreeMap<(i32, i32), u8> = BTreeMap::new();
    let mut closed: BTreeSet<(i32, i32)> = BTreeSet::new();

    let h0 = heuristic(from.x, from.y, &to);
    g.insert((from.x, from.y), 0);
    open.push(Reverse((h0, h0, from.y, from.x)));

    let mut goal_g: Option<u64> = None;
    while let Some(Reverse((f, _h, y, x))) = open.pop() {
        // 等代价波前全部展开（tie-break 落在全部等价前驱上）：
        // 弹出 f > g_goal 即停（h(goal) = 0，f_goal = g_goal）。
        if let Some(gg) = goal_g {
            if f > gg {
                break;
            }
        }
        if !closed.insert((x, y)) {
            continue; // 已定最优 g（启发式一致）；同节点旧条目跳过
        }
        if (x, y) == (to.x, to.y) {
            goal_g = Some(g[&(x, y)]);
            continue;
        }
        let cur_g = g[&(x, y)];
        for (i, &(dx, dy)) in NEIGHBOR_ORDER.iter().enumerate() {
            let (nx, ny) = (x + dx, y + dy);
            if !passable(nx, ny) {
                continue;
            }
            let diagonal = dx != 0 && dy != 0;
            if diagonal && (!passable(x + dx, y) || !passable(x, y + dy)) {
                continue; // 禁切角：对角要求两正交邻格均可走
            }
            let step = if diagonal { COST_DIAG } else { COST_ORTHO };
            let ng = cur_g + step;
            match g.get(&(nx, ny)).copied() {
                None => {
                    g.insert((nx, ny), ng);
                    came.insert((nx, ny), (x, y));
                    came_dir.insert((nx, ny), i as u8);
                    let h = heuristic(nx, ny, &to);
                    open.push(Reverse((ng + h, h, ny, nx)));
                }
                Some(old) if ng < old => {
                    // 严格更优：换父并重开（启发式一致下不应发生在 closed 后）。
                    closed.remove(&(nx, ny));
                    g.insert((nx, ny), ng);
                    came.insert((nx, ny), (x, y));
                    came_dir.insert((nx, ny), i as u8);
                    let h = heuristic(nx, ny, &to);
                    open.push(Reverse((ng + h, h, ny, nx)));
                }
                Some(old) if ng == old && (i as u8) < came_dir[&(nx, ny)] => {
                    // 等代价 tie-break（写死）：**先方向枚举序**（更小方向序换父）。
                    came.insert((nx, ny), (x, y));
                    came_dir.insert((nx, ny), i as u8);
                }
                _ => {}
            }
        }
    }

    if goal_g.is_none() {
        return None;
    }
    // 回溯（came 已按「最小 (g, 方向枚举序) 前驱」定格）。
    let mut path = vec![to.clone()];
    let mut cur = (to.x, to.y);
    while cur != (from.x, from.y) {
        let prev = *came.get(&cur)?;
        path.push(GridPos { x: prev.0, y: prev.1 });
        cur = prev;
    }
    path.reverse();
    Some(path)
}

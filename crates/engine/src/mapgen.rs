//! 确定性随机地图生成（v1：**点对称**、无内部水体）。
//!
//! # 语义契约
//!
//! - 全整数：同 `(MAPGEN_VERSION, MapGenParams)` ⇒ 逐字节同图（可回放/可复现）。
//! - 公平性前提：`walk/build/ore` 与初始实体按 180° 点对称镜像。
//! - `MapData` 仍是静态定义：不改状态哈希语义；生成结果走 [`MapData::hash`]。
//! - v1 不生成内部水体：`MapData` 无水域层，渲染器把内部非可走格当岩地。
//! - 边框 2 格不可走不可建（与 `field_96` 一致）。

use protocol::{GridPos, ItemId};

use crate::map::{validate_map, MapData, MapError};
use crate::rng::RngState;
use crate::ruleset::Ruleset;

/// 生成器版本：改动算法（噪声/阈值/矿田布局/出生点规则）必须 +1。
/// 版本进入回放复现约定，升级 = 旧种子不再得到同一张图。
pub const MAPGEN_VERSION: u32 = 2;

/// 边框宽度（格）：不可走、不可建（渲染器视为水域边框）。
const BORDER: i64 = 2;

/// 岩地占主半区内部面积的比例（百分点）。按 seed 取分位阈值，
/// 保证每张图都有岩地且总量稳定（≈ 整图 5%）。
const ROCK_PERCENT: usize = 94;

/// 每格矿脉储量（与 `duel_64` 一致）。
const ORE_PER_CELL: u32 = 4000;

/// 找出生点失败 / 连通性失败时的重试上限。
const MAX_TRIES: u64 = 8;

/// 生成参数。默认 64×64、MCV（item 1）开局。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapGenParams {
    pub w: u32,
    pub h: u32,
    pub seed: u64,
    /// 初始实体条目（两席各 1 个，点对称放置；5 席图每席 1 个）。
    pub start_item: ItemId,
    /// 席位数（2 = 旧点对称图；5 = 中心 + 四向中点，启发式公平）。
    pub players: u8,
}

impl Default for MapGenParams {
    fn default() -> Self {
        Self { w: 64, h: 64, seed: 0, start_item: 1, players: 2 }
    }
}

/// 生成一张地图。`rules` 用于查初始实体占地（`validate_map` 同源）。
///
/// 地形/出生点/矿田整体按 `salt` 重试；同一 seed 下结果确定。
pub fn generate(p: &MapGenParams, rules: &Ruleset) -> Result<MapData, MapError> {
    if p.w < 16 || p.h < 16 {
        return Err(MapError::InvalidDimensions { w: p.w, h: p.h });
    }
    let mut last = MapError::Parse("mapgen: 未生成".to_string());
    for salt in 0..MAX_TRIES {
        let got = match p.players {
            2 => generate_two(p, rules, salt),
            5 => generate_five(p, rules, salt),
            n => Err(MapError::Parse(format!("mapgen: 不支持的席位数 {n}（仅 2/5）"))),
        };
        match got {
            Ok(m) => return Ok(m),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn generate_two(p: &MapGenParams, rules: &Ruleset, salt: u64) -> Result<MapData, MapError> {
    let (w, h) = (p.w as i64, p.h as i64);
    let n = (p.w * p.h) as usize;
    let (mut walk, mut build) = terrain(p.seed, salt, w, h);

    // ---- 出生点（主半区，5×5 净区中取占地） ----
    let def = rules.items.get(&p.start_item).ok_or(MapError::UnknownItem {
        item: p.start_item,
        at: GridPos { x: 0, y: 0 },
    })?;
    let (fw, fh) = (i64::from(def.footprint.0), i64::from(def.footprint.1));
    let (ax, ay) = find_start(&walk, &build, w, h, fw, fh)?;
    let (mx, my) = (w - fw - ax, h - fh - ay);

    // ---- 矿田（只写主半区，随后镜像） ----
    let base_walk = walk.clone();
    let mut ore = vec![0u32; n];
    place_ore(&mut ore, &base_walk, (ax, ay), w, h, p.seed, salt);
    // 先镜像矿田，再统一把矿格改成「可走不可建」：否则镜像半区的 build 仍是 1，
    // 会破坏点对称并让矿格可建。
    symmetrize(&mut ore, w, h);
    for (idx, &amount) in ore.iter().enumerate() {
        if amount > 0 {
            walk[idx] = 1;
            build[idx] = 0;
        }
    }

    // ---- 连通性 ----
    if !connected(&walk, w, h, (ax, ay), (mx, my)) {
        return Err(MapError::Parse("mapgen: 无法保证连通".to_string()));
    }

    let map = MapData {
        w: p.w,
        h: p.h,
        walk,
        build,
        ore,
        ore_regen_per_tick: 0,
        initial: vec![
            crate::map::InitialEntity {
                owner: 0,
                item: p.start_item,
                at: GridPos { x: ax as i32, y: ay as i32 },
            },
            crate::map::InitialEntity {
                owner: 1,
                item: p.start_item,
                at: GridPos { x: mx as i32, y: my as i32 },
            },
        ],
    };
    validate_map(&map, rules)?;
    Ok(map)
}

/// 5 席图：中心 + 四向中点附近各搜一个 15×15 净区；每席一块等量矿区；
/// 地形沿用现有噪声（保留原有 180° 点对称；不额外做对称工程），靠净区/矿量/连通性保证启发式公平。
fn generate_five(p: &MapGenParams, rules: &Ruleset, salt: u64) -> Result<MapData, MapError> {
    let (w, h) = (p.w as i64, p.h as i64);
    let n = (p.w * p.h) as usize;
    let (mut walk, mut build) = terrain(p.seed, salt, w, h);
    let def = rules.items.get(&p.start_item).ok_or(MapError::UnknownItem {
        item: p.start_item,
        at: GridPos { x: 0, y: 0 },
    })?;
    let (fw, fh) = (i64::from(def.footprint.0), i64::from(def.footprint.1));

    // 中心先，环点后：seat0 中心、seat1..4 环（上/右/下/左）。
    let anchors = [
        (w / 2, h / 2),
        (w / 2, h / 4),
        (3 * w / 4, h / 2),
        (w / 2, 3 * h / 4),
        (w / 4, h / 2),
    ];
    // 5 席基地需要放下建造厂 + 电厂 + 精炼 + 兵营 + 车厂：给 15×15 净区，
    // 否则 AI 的摆放候选会撞到矿格/岩地，精炼厂永远放不下去（实测卡死建造序）。
    let mut spawns = Vec::with_capacity(5);
    for &(ax, ay) in &anchors {
        let (sx, sy) = find_clear_near(&walk, &build, w, h, (ax, ay), fw, fh, 15)?;
        spawns.push((sx, sy));
    }

    // 每席一块半径 3 的等量矿：从出生点向外偏移 18 格，保证全圆在边框内且不压净区。
    let mut ore = vec![0u32; n];
    for (i, &(sx, sy)) in spawns.iter().enumerate() {
        // 固定轴向**向外**偏：矿田离自己出生点比离其他席位更近（中心 +x）。
        let (dx, dy) = match i {
            0 => (1i64, 0i64),
            1 => (0, -1),
            2 => (1, 0),
            3 => (0, 1),
            _ => (-1, 0),
        };
        // 矿田离基地 18 格，避免压住 15×15 净区里 ±6 的摆放候选。
        let cx = (sx + dx * 18).clamp(BORDER + 3, w - BORDER - 4);
        let cy = (sy + dy * 18).clamp(BORDER + 3, h - BORDER - 4);
        for oy in -3..=3i64 {
            for ox in -3..=3i64 {
                if ox * ox + oy * oy > 9 {
                    continue;
                }
                let (x, y) = (cx + ox, cy + oy);
                let idx = (y * w + x) as usize;
                ore[idx] = ORE_PER_CELL;
                walk[idx] = 1;
                build[idx] = 0;
            }
        }
    }

    // 矿田刻完后重新校验基地净区（矿格 build=0，若钳位后压进净区必须重试）。
    for &(sx, sy) in &spawns {
        for dy in -6..=8i64 {
            for dx in -6..=8i64 {
                let (x, y) = (sx + dx, sy + dy);
                if x < 0 || y < 0 || x >= w || y >= h {
                    return Err(MapError::Parse("mapgen: 5 席基地净区越界".to_string()));
                }
                let idx = (y * w + x) as usize;
                if walk[idx] != 1 || build[idx] != 1 {
                    return Err(MapError::Parse("mapgen: 5 席基地净区被矿/岩地占用".to_string()));
                }
            }
        }
    }

    // 5 个出生点两两连通（洪泛从 seat0 出发）。
    if !all_connected(&walk, w, h, &spawns) {
        return Err(MapError::Parse("mapgen: 5 席无法保证连通".to_string()));
    }

    let map = MapData {
        w: p.w,
        h: p.h,
        walk,
        build,
        ore,
        ore_regen_per_tick: 0,
        initial: spawns
            .iter()
            .enumerate()
            .map(|(owner, &(x, y))| crate::map::InitialEntity {
                owner: owner as u8,
                item: p.start_item,
                at: GridPos { x: x as i32, y: y as i32 },
            })
            .collect(),
    };
    validate_map(&map, rules)?;
    Ok(map)
}

/// 在锚点附近环形搜索 `clear×clear` 全可走可建净区，返回净区内居中的占地锚点。
#[allow(clippy::too_many_arguments)]
fn find_clear_near(
    walk: &[u8],
    build: &[u8],
    w: i64,
    h: i64,
    anchor: (i64, i64),
    fw: i64,
    fh: i64,
    clear: i64,
) -> Result<(i64, i64), MapError> {
    let half = clear / 2;
    for r in 0..=24i64 {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (bx, by) = (anchor.0 + dx - half, anchor.1 + dy - half);
                if bx < BORDER || by < BORDER || bx + clear > w - BORDER || by + clear > h - BORDER {
                    continue;
                }
                let ok = (0..clear).all(|yy| {
                    (0..clear).all(|xx| {
                        let idx = ((by + yy) * w + (bx + xx)) as usize;
                        walk[idx] == 1 && build[idx] == 1
                    })
                });
                if ok {
                    return Ok((bx + (clear - fw) / 2, by + (clear - fh) / 2));
                }
            }
        }
    }
    Err(MapError::Parse("mapgen: 找不到 5 席出生净区".to_string()))
}

/// 4 邻洪泛：从首个出生点可达全部出生点（含自身格）。
fn all_connected(walk: &[u8], w: i64, h: i64, spawns: &[(i64, i64)]) -> bool {
    let n = (w * h) as usize;
    let mut seen = vec![false; n];
    let Some(&(sx, sy)) = spawns.first() else { return true };
    let start = (sy * w + sx) as usize;
    if walk[start] != 1 {
        return false;
    }
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(idx) = stack.pop() {
        let (x, y) = ((idx as i64) % w, (idx as i64) / w);
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx >= w || ny >= h {
                continue;
            }
            let ni = (ny * w + nx) as usize;
            if !seen[ni] && walk[ni] == 1 {
                seen[ni] = true;
                stack.push(ni);
            }
        }
    }
    spawns.iter().all(|&(x, y)| seen[(y * w + x) as usize])
}

/// 地形层：2 格边框 + seed 自适应岩地，然后把主半区镜像到另一半。
fn terrain(seed: u64, salt: u64, w: i64, h: i64) -> (Vec<u8>, Vec<u8>) {
    let n = (w * h) as usize;
    // 按 seed 自适应的岩地阈值：取主半区内部噪声的 94 分位。
    // 固定阈值会让一半 seed 完全没有岩地（同图），且个别 seed 岩地过多。
    let mut half_elev: Vec<u32> = Vec::new();
    for y in BORDER..h - BORDER {
        for x in BORDER..w / 2 {
            half_elev.push(elevation(seed, salt, x, y));
        }
    }
    half_elev.sort_unstable();
    let rock_t = if half_elev.is_empty() {
        u32::MAX
    } else {
        half_elev[half_elev.len() * ROCK_PERCENT / 100]
    };

    let mut walk = vec![0u8; n];
    let mut build = vec![0u8; n];
    for y in 0..h {
        for x in 0..w {
            let border = x < BORDER || y < BORDER || x >= w - BORDER || y >= h - BORDER;
            let rock = !border && elevation(seed, salt, x, y) > rock_t;
            let v = if border || rock { 0 } else { 1 };
            let idx = (y * w + x) as usize;
            walk[idx] = v;
            build[idx] = v;
        }
    }
    symmetrize(&mut walk, w, h);
    symmetrize(&mut build, w, h);
    (walk, build)
}

/// 在主半区中部附近找第一个 5×5 的可走可建净区，返回该净区内居中的占地锚点。
fn find_start(
    walk: &[u8],
    build: &[u8],
    w: i64,
    h: i64,
    fw: i64,
    fh: i64,
) -> Result<(i64, i64), MapError> {
    let (cx, cy) = (w / 5, 2 * h / 5);
    for r in 0..=12i64 {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (bx, by) = (cx + dx - 2, cy + dy - 2);
                if bx < BORDER || by < BORDER || bx + 5 > w / 2 || by + 5 > h - BORDER {
                    continue;
                }
                let clear = (0..5).all(|yy| {
                    (0..5).all(|xx| {
                        let idx = ((by + yy) * w + (bx + xx)) as usize;
                        walk[idx] == 1 && build[idx] == 1
                    })
                });
                if clear {
                    return Ok((bx + (5 - fw) / 2, by + (5 - fh) / 2));
                }
            }
        }
    }
    Err(MapError::Parse("mapgen: 找不到出生点".to_string()))
}

/// 主半区放 3 块矿田（A 近出生点半径 2；B/C 半径 3），后由 [`symmetrize`] 镜像。
fn place_ore(
    ore: &mut [u32],
    base_walk: &[u8],
    spawn: (i64, i64),
    w: i64,
    h: i64,
    seed: u64,
    salt: u64,
) {
    let mut rng = RngState(seed ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x0F3D_5A17);
    let spots = [
        // A：出生点斜上方 7–9 格（保证 12 格内有矿）。
        (spawn.0 + 7 + (rng.next() % 3) as i64, spawn.1 - 1 + (rng.next() % 3) as i64, 3i64),
        // B：主半区上缘（争夺点），与 A/C 拉开距离。
        (w / 2 - 6 + (rng.next() % 3) as i64, h / 4 + (rng.next() % 3) as i64, 3),
        // C：主半区下缘，避免三块叠在一起。
        (w / 4 + 4 + (rng.next() % 3) as i64, 3 * h / 4 + (rng.next() % 3) as i64, 4),
    ];
    for (cx, cy, r) in spots {
        let cx = cx.clamp(BORDER + r, w / 2 - r - 1);
        let cy = cy.clamp(BORDER + r, h - BORDER - r - 1);
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy > r * r {
                    continue;
                }
                let (x, y) = (cx + dx, cy + dy);
                if x < BORDER || y < BORDER || x >= w / 2 || y >= h - BORDER {
                    continue;
                }
                // 不压出生净区（锚点周围 5×5）。
                if (x - spawn.0).abs() <= 2 && (y - spawn.1).abs() <= 2 {
                    continue;
                }
                let idx = (y * w + x) as usize;
                if base_walk[idx] == 1 {
                    ore[idx] = ORE_PER_CELL;
                }
            }
        }
    }
}

/// 4 邻洪泛：出生锚点能否到达镜像锚点（含其自身格）。
fn connected(walk: &[u8], w: i64, h: i64, a: (i64, i64), b: (i64, i64)) -> bool {
    let n = (w * h) as usize;
    let mut seen = vec![false; n];
    let start = (a.1 * w + a.0) as usize;
    if walk[start] != 1 {
        return false;
    }
    let target = (b.1 * w + b.0) as usize;
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(idx) = stack.pop() {
        if idx == target {
            return true;
        }
        let (x, y) = ((idx as i64) % w, (idx as i64) / w);
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx >= w || ny >= h {
                continue;
            }
            let ni = (ny * w + nx) as usize;
            if !seen[ni] && walk[ni] == 1 {
                seen[ni] = true;
                stack.push(ni);
            }
        }
    }
    false
}

/// 整数 lattice 噪声（0..=1023）：splitmix64 finalizer 混合 seed/salt/格点坐标。
fn lattice_noise(seed: u64, x: i64, y: i64, salt: u64) -> u32 {
    let mut z = seed
        ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (x as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (y as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 32) & 1023) as u32
}

/// [0, n] → 0..=1024 的平滑权重（3t²-2t³ 的整数近似）。
fn smooth_weight(t: i64, n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    let t = t * 1024 / n;
    t * t * (3 * 1024 - 2 * t) / (1024 * 1024)
}

/// 格点双线性插值的 value noise（0..=1023）；全程整数，无浮点。
fn value_noise(seed: u64, x: i64, y: i64, scale: i64, salt: u64) -> u32 {
    let (gx, gy) = (x.div_euclid(scale), y.div_euclid(scale));
    let (fx, fy) = (x.rem_euclid(scale), y.rem_euclid(scale));
    let a = i64::from(lattice_noise(seed, gx, gy, salt));
    let b = i64::from(lattice_noise(seed, gx + 1, gy, salt));
    let c = i64::from(lattice_noise(seed, gx, gy + 1, salt));
    let d = i64::from(lattice_noise(seed, gx + 1, gy + 1, salt));
    let wx = smooth_weight(fx, scale);
    let wy = smooth_weight(fy, scale);
    let top = a + (b - a) * wx / 1024;
    let bot = c + (d - c) * wx / 1024;
    (top + (bot - top) * wy / 1024) as u32
}

/// 三层噪声加权；值越大越像岩地。`retry` 混入 salt，重试时整图重生成。
fn elevation(seed: u64, salt: u64, x: i64, y: i64) -> u32 {
    let s = |k: u64| salt.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ k;
    (value_noise(seed, x, y, 16, s(11)) * 5
        + value_noise(seed, x, y, 8, s(12)) * 3
        + value_noise(seed, x, y, 4, s(13)) * 2)
        / 10
}

/// 180° 点对称化：主半区（含中线/中列的“上半”）写入镜像格。
fn symmetrize<T: Copy>(layer: &mut [T], w: i64, h: i64) {
    for y in 0..h {
        for x in 0..w / 2 {
            let i = (y * w + x) as usize;
            let j = ((h - 1 - y) * w + (w - 1 - x)) as usize;
            layer[j] = layer[i];
        }
    }
    if w % 2 == 1 {
        let x = w / 2;
        for y in 0..h / 2 {
            let i = (y * w + x) as usize;
            let j = ((h - 1 - y) * w + x) as usize;
            layer[j] = layer[i];
        }
    }
}


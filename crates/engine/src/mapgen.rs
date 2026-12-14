//! 确定性随机地图生成（v1：**点对称**、无内部水体）。
//!
//! # 语义契约
//!
//! - 全整数：同 `(MAPGEN_VERSION, MapGenParams)` ⇒ 逐字节同图（可回放/可复现）。
//! - 公平性前提：`walk/build/ore` 与初始实体按 180° 点对称镜像。
//! - `MapData` 仍是静态定义：不改状态哈希语义；生成结果走 [`MapData::hash`]。
//! - v1 不生成内部水体：`MapData` 无水域层，渲染器把内部非可走格当岩地。
//! - 边框 2 格不可走不可建（与 `field_96` 一致）。

use protocol::ItemId;

use crate::map::{MapData, MapError};
use crate::ruleset::Ruleset;

/// 生成器版本：改动算法（噪声/阈值/矿田布局/出生点规则）必须 +1。
/// 版本进入回放复现约定，升级 = 旧种子不再得到同一张图。
pub const MAPGEN_VERSION: u32 = 1;

/// 边框宽度（格）：不可走、不可建（渲染器视为水域边框）。
const BORDER: i64 = 2;

/// 岩地占主半区内部面积的比例（百分点）。按 seed 取分位阈值，
/// 保证每张图都有岩地且总量稳定（≈ 整图 5%）。
const ROCK_PERCENT: usize = 94;

/// 生成参数。默认 64×64、MCV（item 1）开局。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapGenParams {
    pub w: u32,
    pub h: u32,
    pub seed: u64,
    /// 初始实体条目（两席各 1 个，点对称放置）。
    pub start_item: ItemId,
}

impl Default for MapGenParams {
    fn default() -> Self {
        Self { w: 64, h: 64, seed: 0, start_item: 1 }
    }
}

/// 生成一张地图。`rules` 用于查初始实体占地（`validate_map` 同源）。
pub fn generate(p: &MapGenParams, _rules: &Ruleset) -> Result<MapData, MapError> {
    if p.w < 16 || p.h < 16 {
        return Err(MapError::InvalidDimensions { w: p.w, h: p.h });
    }
    let (w, h) = (p.w as i64, p.h as i64);
    let n = (p.w * p.h) as usize;

    let mut walk = vec![0u8; n];
    let mut build = vec![0u8; n];

    // 按 seed 自适应的岩地阈值：取主半区内部噪声的 94 分位。
    // 固定阈值会让一半 seed 完全没有岩地（同图），且个别 seed 岩地过多。
    let mut half_elev: Vec<u32> = Vec::new();
    for y in BORDER..h - BORDER {
        for x in BORDER..w / 2 {
            half_elev.push(elevation(p.seed, x, y));
        }
    }
    half_elev.sort_unstable();
    let rock_t = if half_elev.is_empty() {
        u32::MAX
    } else {
        half_elev[half_elev.len() * ROCK_PERCENT / 100]
    };

    for y in 0..h {
        for x in 0..w {
            let border = x < BORDER || y < BORDER || x >= w - BORDER || y >= h - BORDER;
            let rock = !border && elevation(p.seed, x, y) > rock_t;
            let v = if border || rock { 0 } else { 1 };
            let idx = (y * w + x) as usize;
            walk[idx] = v;
            build[idx] = v;
        }
    }
    symmetrize(&mut walk, w, h);
    symmetrize(&mut build, w, h);

    Ok(MapData {
        w: p.w,
        h: p.h,
        walk,
        build,
        ore: vec![0; n],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    })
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

/// 三层噪声加权；值越大越像岩地。
fn elevation(seed: u64, x: i64, y: i64) -> u32 {
    (value_noise(seed, x, y, 16, 11) * 5
        + value_noise(seed, x, y, 8, 12) * 3
        + value_noise(seed, x, y, 4, 13) * 2)
        / 10
}

/// 180° 点对称化：主半区（含中线/中列的“上半”）写入镜像格。
fn symmetrize(layer: &mut [u8], w: i64, h: i64) {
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


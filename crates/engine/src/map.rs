//! 地图数据表与放置校验（Task 8）。
//!
//! # 语义契约
//!
//! - **[`validate_map`] 必须在创建世界/开局之前调用，失败即拒绝开局**（不是警告）：
//!   地图加载校验查层尺寸、初始实体引用/越界/地形/互相重叠，以及**每席位
//!   建造手段类初始实体 ≤ 1**（[`MapError::ExtraDeployableFactory`]，
//!   第一版禁第二基地——只查生产队列会漏掉地图编辑器塞进来的额外 MCV）。
//!   建造手段判定与数据表校验同源（[`crate::ruleset::BuildMethod`]）：
//!   `build_method().is_some()` 即计入（[`crate::ruleset::BuildMethod::DeployableFactory`]
//!   与 [`crate::ruleset::BuildMethod::Conyard`] 同计）——初始允许「1 MCV」或
//!   「1 建造厂」开局二选一，但每席位合计 ≤ 1（第一版数据用 MCV 开局）。
//! - **[`can_place`] 多格占地校验**：条目 `footprint` 逐格查边界（[`PlaceError::OutOfBounds`]）、
//!   walk/build 两层（[`PlaceError::BlockedCell`]）、与 [`WorldState::entities`] 碰撞
//!   （[`PlaceError::Occupied`]）。`Ok` 返回条目占地（供放置预览）。
//! - **建筑建造范围（[`in_build_radius`] / [`BUILD_RADIUS`]）**：`Place` 放置建筑
//!   还必须落在**己方任意已有建筑**足迹的 8 格（边到边 Chebyshev）内，防止全图
//!   任意放置；范围随新建建筑向外扩展。敌建筑不计入；MCV 部署（`deploy`）只走
//!   [`can_place`]，不受建造范围限制。
//! - **锚点语义**：`at` 与实体 `pos_*` 均为**占地矩形左上角格**（实体定点坐标 =
//!   格坐标 × [`protocol::COORD_SCALE`]）；矩形为 `[x, x+w) × [y, y+h)` 左闭右开。
//!   世界中查不到条目的实体保守按 1×1 占地。
//! - 权威数值禁浮点；坐标一律 `i64` 算术防 `i32` 溢出。
//! - 地图为**静态定义**（[`MapData`]），不是权威状态（[`crate::state::MapState`]）
//!   ——本文件不新增任何哈希覆盖字段。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use protocol::{EntityId, Fixed, GridPos, ItemId, PlayerId, COORD_SCALE, MAX_SEATS};

use crate::ruleset::{Footprint, ItemCategory, Ruleset};
use crate::state::{Entity, MapState, MoveIntegrator, WorldState};

/// 静态地图定义（64×64 为第一版对局图；结构本身不限尺寸）。
#[derive(Clone, Debug, PartialEq)]
pub struct MapData {
    /// 宽（格）。
    pub w: u32,
    /// 高（格）。
    pub h: u32,
    /// 可走层：0 = 不可走，1 = 可走（行主序，索引 = y * w + x）。
    pub walk: Vec<u8>,
    /// 可建层：0 = 不可建，1 = 可建（行主序）。
    pub build: Vec<u8>,
    /// 矿脉储量层：每格储量（0 = 无矿；行主序）。
    pub ore: Vec<u32>,
    /// **协议 schema 预留：矿脉再生速率**（每 tick 每矿格恢复量；默认 0 = 不再生）。
    /// v1 **不实现再生逻辑**（M4/debt），仅占位与默认值；参与 [`MapData::hash`]
    /// （静态定义字段，避免未来数据静默不进哈希）。
    pub ore_regen_per_tick: u32,
    /// 初始实体列表（第一版：两席位各 1 个 MCV）。
    pub initial: Vec<InitialEntity>,
}

/// 初始实体（地图自带，创建世界时成批放入）。
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct InitialEntity {
    /// 归属席位。
    pub owner: PlayerId,
    /// 条目 ID（必须在 [`Ruleset`] 中存在）。
    pub item: ItemId,
    /// 占地矩形左上角格。
    pub at: GridPos,
}

/// 地图哈希域分隔前缀（[`MapData::hash`] 编码结构版本）。
const MAP_DOMAIN: &[u8] = b"ra2-map-v2";

/// 地图加载/校验失败（失败即拒绝开局）。
#[derive(Clone, Debug, PartialEq)]
pub enum MapError {
    /// TOML 解析失败或类型/取值不符。
    Parse(String),
    /// 地图尺寸非法（w 或 h 为 0）。
    InvalidDimensions { w: u32, h: u32 },
    /// 层数据总长 ≠ w*h。
    LayerSizeMismatch { layer: &'static str, expected: usize, got: usize },
    /// 层行数 ≠ h。
    LayerRowCount { layer: &'static str, expected: usize, got: usize },
    /// 层某行列数 ≠ w。
    LayerRowMismatch { layer: &'static str, row: usize, expected: usize, got: usize },
    /// 初始实体越界。
    OutOfBounds { at: GridPos },
    /// 初始实体压到不可走/不可建格。
    BlockedCell { at: GridPos },
    /// 初始实体互相重叠。
    Occupied { at: GridPos },
    /// 初始实体引用未知条目。
    UnknownItem { item: ItemId, at: GridPos },
    /// 同席位建造手段类初始实体超限（`build_method().is_some()` 计数，第一版每席位 ≤ 1）。
    ExtraDeployableFactory { owner: PlayerId },
    /// 席位数超限（多席位上限 [`MAX_SEATS`]）。
    TooManyPlayers { got: usize },
    /// 席位号不连续（必须恰为 `0..N-1`）。
    SeatGap { expected: PlayerId, got: PlayerId },
}

/// 放置校验失败。
#[derive(Clone, Debug, PartialEq)]
pub enum PlaceError {
    /// 条目不在规则表中。
    UnknownItem { item: ItemId },
    /// 占地越出地图。
    OutOfBounds { at: GridPos },
    /// 占地压到不可走/不可建格。
    BlockedCell { at: GridPos },
    /// 占地压到已有实体（报放置锚点）。
    Occupied { at: GridPos },
    /// 新建筑离己方任意建筑过远（建造范围外）。
    TooFarFromBase { at: GridPos, radius: i64 },
    /// 占地压到矿格（R2a 矿格禁建）。
    OnOre { at: GridPos },
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MapError::Parse(e) => write!(f, "地图解析失败: {e}"),
            MapError::InvalidDimensions { w, h } => write!(f, "地图尺寸非法: {w}×{h}"),
            MapError::LayerSizeMismatch { layer, expected, got } => {
                write!(f, "层 {layer} 总长不符: 期望 {expected}，得到 {got}")
            }
            MapError::LayerRowCount { layer, expected, got } => {
                write!(f, "层 {layer} 行数不符: 期望 {expected}，得到 {got}")
            }
            MapError::LayerRowMismatch { layer, row, expected, got } => {
                write!(f, "层 {layer} 第 {row} 行列数不符: 期望 {expected}，得到 {got}")
            }
            MapError::OutOfBounds { at } => write!(f, "初始实体越界: ({}, {})", at.x, at.y),
            MapError::BlockedCell { at } => write!(f, "初始实体压不可走/不可建格: ({}, {})", at.x, at.y),
            MapError::Occupied { at } => write!(f, "初始实体重叠: ({}, {})", at.x, at.y),
            MapError::UnknownItem { item, at } => {
                write!(f, "初始实体未知条目 {item}: ({}, {})", at.x, at.y)
            }
            MapError::ExtraDeployableFactory { owner } => {
                write!(f, "席位 {owner} 建造手段类初始实体超限（每席位 ≤ 1）")
            }
            MapError::TooManyPlayers { got } => {
                write!(f, "席位数 {got} 超限（至多 {MAX_SEATS} 席位）")
            }
            MapError::SeatGap { expected, got } => {
                write!(f, "席位号不连续：期望 {expected}，得到 {got}")
            }
        }
    }
}

impl std::error::Error for MapError {}

impl fmt::Display for PlaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaceError::UnknownItem { item } => write!(f, "未知条目: {item}"),
            PlaceError::OutOfBounds { at } => write!(f, "放置越界: ({}, {})", at.x, at.y),
            PlaceError::BlockedCell { at } => write!(f, "放置压不可走/不可建格: ({}, {})", at.x, at.y),
            PlaceError::Occupied { at } => write!(f, "放置压到已有实体: ({}, {})", at.x, at.y),
            PlaceError::TooFarFromBase { at, radius } => {
                write!(f, "建造范围外（距己方建筑 > {radius} 格）: ({}, {})", at.x, at.y)
            }
            PlaceError::OnOre { at } => write!(f, "不能建在矿上: ({}, {})", at.x, at.y),
        }
    }
}

impl std::error::Error for PlaceError {}

/// 地图加载校验：**必须先于世界创建调用，失败拒绝开局**。
///
/// 查：尺寸/层长度 → 逐个初始实体（条目存在、footprint 越界、walk/build 两层、
/// 与前序初始实体不重叠）→ 每席位建造手段类 ≤ 1（[`MapError::ExtraDeployableFactory`]）。
///
/// 计数口径 = **建造手段抽象**：`build_method().is_some()`（[`crate::ruleset::BuildMethod::DeployableFactory`]
/// 与 [`crate::ruleset::BuildMethod::Conyard`] 同计）。初始允许「1 MCV」或「1 建造厂」
/// 开局二选一，但每席位合计 ≤ 1（第一版数据用 MCV 开局）——防地图编辑器塞第二个
/// 基地（建造厂本体同样计入）。
pub fn validate_map(map: &MapData, rules: &Ruleset) -> Result<(), MapError> {
    if map.w == 0 || map.h == 0 {
        return Err(MapError::InvalidDimensions { w: map.w, h: map.h });
    }
    let n = (map.w as usize) * (map.h as usize);
    for (layer, len) in [("walk", map.walk.len()), ("build", map.build.len()), ("ore", map.ore.len())] {
        if len != n {
            return Err(MapError::LayerSizeMismatch { layer, expected: n, got: len });
        }
    }

    // 席位集合先整体收集：上限 + 连续 `0..N-1`（与初始实体文件顺序无关）。
    let owners: BTreeSet<PlayerId> = map.initial.iter().map(|e| e.owner).collect();
    if owners.len() > MAX_SEATS as usize {
        return Err(MapError::TooManyPlayers { got: owners.len() });
    }
    for (expected, &owner) in owners.iter().enumerate() {
        if owner != expected as PlayerId {
            return Err(MapError::SeatGap { expected: expected as PlayerId, got: owner });
        }
    }

    let mut rects: Vec<(i64, i64, i64, i64)> = Vec::with_capacity(map.initial.len());
    let mut deploy_count: BTreeMap<PlayerId, u32> = BTreeMap::new();
    for e in &map.initial {
        let def = rules
            .items
            .get(&e.item)
            .ok_or_else(|| MapError::UnknownItem { item: e.item, at: e.at.clone() })?;
        let (fw, fh) = (i64::from(def.footprint.0), i64::from(def.footprint.1));
        let (ax, ay) = (i64::from(e.at.x), i64::from(e.at.y));
        for dy in 0..fh {
            for dx in 0..fw {
                let (x, y) = (ax + dx, ay + dy);
                if x < 0 || y < 0 || x >= i64::from(map.w) || y >= i64::from(map.h) {
                    return Err(MapError::OutOfBounds { at: e.at.clone() });
                }
                if !cell_placeable(map, x, y) {
                    return Err(MapError::BlockedCell { at: GridPos { x: x as i32, y: y as i32 } });
                }
            }
        }
        for &(px, py, pw, ph) in &rects {
            if rects_overlap(ax, ay, fw, fh, px, py, pw, ph) {
                return Err(MapError::Occupied { at: e.at.clone() });
            }
        }
        rects.push((ax, ay, fw, fh));

        if def.build_method().is_some() {
            let count = deploy_count.entry(e.owner).or_insert(0);
            *count += 1;
            if *count > 1 {
                return Err(MapError::ExtraDeployableFactory { owner: e.owner });
            }
        }
    }
    Ok(())
}

/// 历史默认建造半径（兼容客户端旧引用）；引擎权威值读
/// [`Ruleset::build_radius`]（first.toml 必填字段，P6 R1）。
pub const BUILD_RADIUS: i64 = crate::ruleset::DEFAULT_BUILD_RADIUS;

/// 两个轴对齐占地矩形（左闭右开）的边到边 Chebyshev 距离是否 ≤ `radius`。
/// 参数顺序：新建筑 `(ax, ay, aw, ah)` → 已有建筑 `(bx, by, bw, bh)`。
pub fn rects_within_radius(
    ax: i64,
    ay: i64,
    aw: i64,
    ah: i64,
    bx: i64,
    by: i64,
    bw: i64,
    bh: i64,
    radius: i64,
) -> bool {
    let dx = (bx - (ax + aw - 1)).max(ax - (bx + bw - 1)).max(0);
    let dy = (by - (ay + ah - 1)).max(ay - (by + bh - 1)).max(0);
    dx.max(dy) <= radius
}

/// 新建筑是否在己方建造范围内（基于 `(owner, item, 左上角格)` 迭代器）。
fn within_build_radius(
    rules: &Ruleset,
    mut occupants: impl Iterator<Item = (PlayerId, ItemId, GridPos)>,
    player: PlayerId,
    item: ItemId,
    at: GridPos,
) -> bool {
    let Some(def) = rules.items.get(&item) else { return false };
    let (aw, ah) = (i64::from(def.footprint.0), i64::from(def.footprint.1));
    let (ax, ay) = (i64::from(at.x), i64::from(at.y));
    occupants.any(|(owner, kind, pos)| {
        if owner != player {
            return false;
        }
        let Some(ed) = rules.items.get(&kind) else {
            return false;
        };
        if ed.category != ItemCategory::Building {
            return false;
        }
        let (bw, bh) = (i64::from(ed.footprint.0), i64::from(ed.footprint.1));
        let (bx, by) = (i64::from(pos.x), i64::from(pos.y));
        rects_within_radius(ax, ay, aw, ah, bx, by, bw, bh, rules.build_radius)
    })
}

/// 新建筑是否在己方建造范围内：与**己方任意建筑**足迹的边到边 Chebyshev 距离
/// ≤ [`Ruleset::build_radius`]。没有己方建筑 → `false`（首个建造厂由 MCV 部署产生，
/// 不走 `Place`，因此不会误伤部署）。
pub fn in_build_radius(
    world: &WorldState,
    rules: &Ruleset,
    player: PlayerId,
    item: ItemId,
    at: GridPos,
) -> bool {
    let occupants = world.entities.values().map(|e| {
        (
            e.owner,
            e.kind,
            GridPos {
                x: e.pos_x.0.div_euclid(COORD_SCALE) as i32,
                y: e.pos_y.0.div_euclid(COORD_SCALE) as i32,
            },
        )
    });
    within_build_radius(rules, occupants, player, item, at)
}

/// 放置判定的唯一实现：引擎 `apply_place` 与客户端预览共用。
///
/// `occupants` = 现有实体的 `(owner, item, 左上角格)`；`ore` = 矿格储量函数
/// （R2a 矿格禁建）。依次校验：条目存在 → 边界 → walk/build 两层 → 矿格 →
/// 与已有实体占地碰撞 → **己方建造范围**（[`Ruleset::build_radius`]）。
/// `Ok(())` 表示可放置。错误类型/顺序与旧 `can_place` + `in_build_radius` 一致。
pub fn placement_check(
    map: &MapData,
    rules: &Ruleset,
    occupants: impl Iterator<Item = (PlayerId, ItemId, GridPos)> + Clone,
    ore: &dyn Fn(i32, i32) -> u32,
    player: PlayerId,
    item: ItemId,
    at: GridPos,
) -> Result<(), PlaceError> {
    let def = rules.items.get(&item).ok_or(PlaceError::UnknownItem { item })?;
    let fp = def.footprint;
    let (fw, fh) = (i64::from(fp.0), i64::from(fp.1));
    let (ax, ay) = (i64::from(at.x), i64::from(at.y));

    for dy in 0..fh {
        for dx in 0..fw {
            let (x, y) = (ax + dx, ay + dy);
            if x < 0 || y < 0 || x >= i64::from(map.w) || y >= i64::from(map.h) {
                return Err(PlaceError::OutOfBounds { at });
            }
            if !cell_placeable(map, x, y) {
                return Err(PlaceError::BlockedCell { at: GridPos { x: x as i32, y: y as i32 } });
            }
            // R2a：矿格禁建（矿被建筑压住会永久浪费；MCV 部署同走本校验）。
            if ore(x as i32, y as i32) > 0 {
                return Err(PlaceError::OnOre { at: GridPos { x: x as i32, y: y as i32 } });
            }
        }
    }

    for (_owner, kind, pos) in occupants.clone() {
        // 查不到条目的实体保守按 1×1 占地。
        let (ew, eh) = rules
            .items
            .get(&kind)
            .map(|d| (i64::from(d.footprint.0), i64::from(d.footprint.1)))
            .unwrap_or((1, 1));
        let (ex, ey) = (i64::from(pos.x), i64::from(pos.y));
        if rects_overlap(ax, ay, fw, fh, ex, ey, ew, eh) {
            return Err(PlaceError::Occupied { at });
        }
    }

    if !within_build_radius(rules, occupants, player, item, at) {
        return Err(PlaceError::TooFarFromBase { at, radius: rules.build_radius });
    }
    Ok(())
}

/// 多格占地放置校验：边界 + walk/build 两层 + 矿格 + 与世界实体碰撞。
///
/// `Ok` 返回条目 [`Footprint`]（供放置预览）；`at` = 占地矩形左上角格。
/// 与 [`validate_map`] 同源规则：地形判定、建造手段锚点共用同一数据表。
/// **不含建造范围**：建筑 `Place` 还需 [`in_build_radius`]；MCV 部署只走本函数。
/// 与 [`placement_check`] 共享同一套占地/地形校验核心。
pub fn can_place(
    map: &MapData,
    world: &WorldState,
    rules: &Ruleset,
    item: ItemId,
    at: GridPos,
) -> Result<Footprint, PlaceError> {
    can_place_ignoring(map, world, rules, item, at, None)
}

/// 同 [`can_place`]，但占地碰撞检查可跳过 `ignore` 实体（PF3：部署 MCV 时排除自身，
/// 避免克隆整个世界）。
pub fn can_place_ignoring(
    map: &MapData,
    world: &WorldState,
    rules: &Ruleset,
    item: ItemId,
    at: GridPos,
    ignore: Option<EntityId>,
) -> Result<Footprint, PlaceError> {
    let def = rules.items.get(&item).ok_or(PlaceError::UnknownItem { item })?;
    let fp = def.footprint;
    let (fw, fh) = (i64::from(fp.0), i64::from(fp.1));
    let (ax, ay) = (i64::from(at.x), i64::from(at.y));

    for dy in 0..fh {
        for dx in 0..fw {
            let (x, y) = (ax + dx, ay + dy);
            if x < 0 || y < 0 || x >= i64::from(map.w) || y >= i64::from(map.h) {
                return Err(PlaceError::OutOfBounds { at });
            }
            if !cell_placeable(map, x, y) {
                return Err(PlaceError::BlockedCell { at: GridPos { x: x as i32, y: y as i32 } });
            }
            // R2a：矿格禁建（矿被建筑压住会永久浪费；MCV 部署同走本校验）。
            let idx = (y * i64::from(map.w) + x) as usize;
            if map.ore.get(idx).copied().unwrap_or(0) > 0 {
                return Err(PlaceError::OnOre { at: GridPos { x: x as i32, y: y as i32 } });
            }
        }
    }

    for e in world.entities.values() {
        if Some(e.id) == ignore {
            continue;
        }
        // 查不到条目的实体保守按 1×1 占地。
        let (ew, eh) = rules
            .items
            .get(&e.kind)
            .map(|d| (i64::from(d.footprint.0), i64::from(d.footprint.1)))
            .unwrap_or((1, 1));
        // 实体 pos = 占地矩形左上角（定点，COORD_SCALE/格）。
        let ex = e.pos_x.0.div_euclid(COORD_SCALE);
        let ey = e.pos_y.0.div_euclid(COORD_SCALE);
        if rects_overlap(ax, ay, fw, fh, ex, ey, ew, eh) {
            return Err(PlaceError::Occupied { at });
        }
    }
    Ok(fp)
}

/// 单格可放置判定：边界内 + walk/build 两层均可。
fn cell_placeable(map: &MapData, x: i64, y: i64) -> bool {
    let idx = (y * i64::from(map.w) + x) as usize;
    map.walk[idx] != 0 && map.build[idx] != 0
}

/// 轴对齐矩形相交（左闭右开）。
fn rects_overlap(ax: i64, ay: i64, aw: i64, ah: i64, bx: i64, by: i64, bw: i64, bh: i64) -> bool {
    ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
}

// ---- TOML 文件 schema（私有；拒绝未知字段/缺字段）----

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MapFile {
    /// 仅供人读与字段校验（缺字段/拼错即拒载），不消费。
    #[allow(dead_code)]
    name: String,
    w: u32,
    h: u32,
    walk: Vec<Vec<u32>>,
    build: Vec<Vec<u32>>,
    ore: Vec<Vec<u32>>,
    /// 矿脉再生速率（预留，默认 0 = 不再生；v1 不实现，见 [`MapData::ore_regen_per_tick`]）。
    #[serde(default)]
    ore_regen_per_tick: u32,
    #[serde(default)]
    initial: Vec<InitialEntity>,
}

impl MapData {
    /// 静态地图 → 权威初值（[`MapState`]）：矿脉储量取 `ore` 层逐格初值
    /// （0 = 无矿不入表；`ore_amounts` 语义见 [`crate::state::MapState`]）。
    /// `cells` 层取静态 `walk` 层副本（0 = 不可走、1 = 可走，寻路唯一读取口径，
    /// Task 14 定义），`w`/`h` 同步带入。
    pub fn initial_state(&self) -> MapState {
        let mut ore_amounts = BTreeMap::new();
        for (idx, &amount) in self.ore.iter().enumerate() {
            if amount > 0 {
                let x = (idx % self.w as usize) as i32;
                let y = (idx / self.w as usize) as i32;
                ore_amounts.insert((x, y), amount);
            }
        }
        MapState::new(self.w, self.h, self.walk.clone(), ore_amounts)
    }

    /// 地图初始实体 → [`Entity`]（**不变量生产端**之一：`deploy`/`miner` 初值
    /// 一律走 [`crate::deploy::initial_deploy_state`] /
    /// [`crate::economy::mining::initial_miner_state`]——「地图初始实体与出兵创建
    /// `Entity` 一律走 `initial_miner_state`」红线，`miner: Some ⟺ mine_ore` 由此建立）。
    ///
    /// id 按 `initial` 文件内顺序分配（文件序即确定性输入的一部分）；满血
    /// （条目 `hp`）、无指令、零积分器。条目缺失规则表属不变量违例
    /// （[`validate_map`] 前置已拒），防御性跳过不 panic。席位与开局资金由
    /// [`crate::engine::Engine::new`] 按 `owner` 建立（[`Ruleset::starting_funds`]）。
    pub fn initial_entities(&self, rules: &Ruleset) -> Vec<Entity> {
        self.initial
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let def = rules.items.get(&e.item)?;
                Some(Entity {
                    id: i as u64,
                    owner: e.owner,
                    kind: e.item,
                    pos_x: Fixed(i64::from(e.at.x) * COORD_SCALE),
                    pos_y: Fixed(i64::from(e.at.y) * COORD_SCALE),
                    hp: def.hp,
                    move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
                    order: None,
                    move_target: None,
                    attack_target: None,
                    attack_cooldown: 0,
                    auto_attack: false,
                    repairing: false,
                    deploy: crate::deploy::initial_deploy_state(e.item, def),
                    miner: crate::economy::mining::initial_miner_state(def),
                })
            })
            .collect()
    }

    /// 地图哈希（blake3 小写十六进制）：日志头/握手 `map_hash` 的**真哈希**口径
    ///（覆盖 `w`/`h`/`walk`/`build`/`ore`/`ore_regen_per_tick`/`initial` 全部
    /// 静态定义）。编码纪律同 [`crate::ruleset::Ruleset::hash`]（定长大端 + 个数前缀；
    /// 层为行主序原样字节）。**预留字段 `ore_regen_per_tick` 也入哈希**（默认 0）。
    pub fn hash(&self) -> String {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(MAP_DOMAIN);
        out.extend_from_slice(&self.w.to_be_bytes());
        out.extend_from_slice(&self.h.to_be_bytes());
        out.extend_from_slice(&(self.walk.len() as u64).to_be_bytes());
        out.extend_from_slice(&self.walk);
        out.extend_from_slice(&(self.build.len() as u64).to_be_bytes());
        out.extend_from_slice(&self.build);
        out.extend_from_slice(&(self.ore.len() as u64).to_be_bytes());
        for &a in &self.ore {
            out.extend_from_slice(&a.to_be_bytes());
        }
        out.extend_from_slice(&self.ore_regen_per_tick.to_be_bytes());
        out.extend_from_slice(&(self.initial.len() as u64).to_be_bytes());
        for e in &self.initial {
            out.push(e.owner);
            out.extend_from_slice(&e.item.to_be_bytes());
            out.extend_from_slice(&e.at.x.to_be_bytes());
            out.extend_from_slice(&e.at.y.to_be_bytes());
        }
        blake3::hash(&out).to_hex().to_string()
    }

    /// 导出为 `from_toml` 可回读的 TOML（`name` 仅人读；`from_toml` 不消费）。
    pub fn to_toml(&self, name: &str) -> String {
        fn rows(data: &[u32], w: usize) -> Vec<Vec<u32>> {
            data.chunks(w).map(|c| c.to_vec()).collect()
        }
        #[derive(serde::Serialize)]
        struct Out<'a> {
            name: &'a str,
            w: u32,
            h: u32,
            walk: Vec<Vec<u32>>,
            build: Vec<Vec<u32>>,
            ore: Vec<Vec<u32>>,
            ore_regen_per_tick: u32,
            initial: &'a [InitialEntity],
        }
        let walk: Vec<u32> = self.walk.iter().map(|&v| v as u32).collect();
        let build: Vec<u32> = self.build.iter().map(|&v| v as u32).collect();
        let w = self.w as usize;
        toml::to_string(&Out {
            name,
            w: self.w,
            h: self.h,
            walk: rows(&walk, w),
            build: rows(&build, w),
            ore: rows(&self.ore, w),
            ore_regen_per_tick: self.ore_regen_per_tick,
            initial: &self.initial,
        })
        .expect("MapData 只含可序列化字段")
    }

    /// 从 TOML 文本加载地图定义（**不含规则校验**——加载后必须走
    /// [`validate_map`] 才能开局）。层为行主序嵌套数组（h 行 × w 列）。
    pub fn from_toml(text: &str) -> Result<MapData, MapError> {        let f: MapFile = toml::from_str(text).map_err(|e| MapError::Parse(e.to_string()))?;
        if f.w == 0 || f.h == 0 {
            return Err(MapError::InvalidDimensions { w: f.w, h: f.h });
        }
        let walk = flatten_layer("walk", f.w, f.h, f.walk)?;
        let build = flatten_layer("build", f.w, f.h, f.build)?;
        let ore = flatten_layer("ore", f.w, f.h, f.ore)?;
        // walk/build 取值契约：0/1。
        for (layer, data) in [("walk", &walk), ("build", &build)] {
            for (i, &v) in data.iter().enumerate() {
                if v > 1 {
                    return Err(MapError::Parse(format!("层 {layer} 第 {i} 格取值 {v} 越契约（0/1）")));
                }
            }
        }
        Ok(MapData {
            w: f.w,
            h: f.h,
            walk: walk.into_iter().map(|v| v as u8).collect(),
            build: build.into_iter().map(|v| v as u8).collect(),
            ore,
            ore_regen_per_tick: f.ore_regen_per_tick,
            initial: f.initial,
        })
    }
}

/// 嵌套行 → 行主序平铺（行数 = h、每行列数 = w，不符报行形状错误）。
fn flatten_layer(
    layer: &'static str,
    w: u32,
    h: u32,
    rows: Vec<Vec<u32>>,
) -> Result<Vec<u32>, MapError> {
    if rows.len() != h as usize {
        return Err(MapError::LayerRowCount { layer, expected: h as usize, got: rows.len() });
    }
    let mut out = Vec::with_capacity(w as usize * h as usize);
    for (y, row) in rows.into_iter().enumerate() {
        if row.len() != w as usize {
            return Err(MapError::LayerRowMismatch {
                layer,
                row: y,
                expected: w as usize,
                got: row.len(),
            });
        }
        out.extend(row);
    }
    Ok(out)
}

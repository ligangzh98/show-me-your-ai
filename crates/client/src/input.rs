//! 输入 → 指令映射（**纯函数层**）：屏幕坐标 → [`GridPos`]、框选、放置预览、
//! 键位 → [`PlayerCommand`]。
//!
//! # 语义契约
//!
//! - **零模拟逻辑**（设计反目标）：本层只把人类操作翻译成 Task 13 协议指令
//!   （[`CommandKind`] 带 `units` 选择集 + 严格递增 `seq`），权威判定全在引擎。
//!   [`placement_ok`] 是**渲染层预览**（红/绿框提示），引擎 `Place` 应用阶段
//!   才是权威——预览与引擎不一致时以引擎为准（预览不产生任何世界效果）。
//! - **旁观只读**（双保险其一）：[`UiState::on_event`] 对 [`Role::Spectator`]
//!   席位**永不**产出指令（其二是引擎侧 `Session::check_submit` 拒 `WrongRole`）。
//! - 本模块**不依赖 macroquad**：[`Ev`] 是抽象输入事件（屏幕像素坐标），
//!   可直接单测；`render.rs` 负责画、`main.rs` 负责把 macroquad 事件转成 [`Ev`]。
//! - 生产队列面板 = **本地命令侧账**（[`UiState::queue`]）：线上观察
//!   （[`protocol::Observation`]）不含引擎队列字段（协议明文禁聚合面），
//!   面板只显示本客户端已提交的生产单（渲染层状态，随实体出现/放置收敛）。

use engine::ruleset::{ItemCategory, Ruleset};
use engine::MapData;
use protocol::{
    CommandKind, EntityId, EntityView, GridPos, ItemId, Observation, PlayerCommand, PlayerId,
    PlayerResultView, COORD_SCALE,
};
use std::collections::BTreeMap;

use crate::l10n::{self, Lang};

// ---- 布局常量（`render.rs` 共用）----

/// 建造菜单起点 X。
pub const MENU_X: f32 = 12.0;
/// 建造菜单起点 Y。
pub const MENU_Y: f32 = 170.0;
/// 建造菜单行宽。
pub const MENU_W: f32 = 300.0;
/// 建造菜单行高。
pub const MENU_ROW_H: f32 = 36.0;

/// 相机：屏幕中心对应的世界格坐标 + 缩放（像素/格）。
#[derive(Debug, Clone, PartialEq)]
pub struct Camera {
    /// 屏幕中心的世界 X（格，浮点）。
    pub x: f32,
    /// 屏幕中心的世界 Y（格）。
    pub y: f32,
    /// 缩放：像素 / 格。
    pub zoom: f32,
}

impl Camera {
    /// 等轴投影：格 → 屏幕（1 格宽 = `zoom` 像素，高为其半）。
    ///
    /// **平移吸附整像素**：把相机的平移量取整到屏幕像素，多出来的小数部分放进
    /// `off`（与 `unproject` 共用，所以拾取依旧精确）。这样地面、地物、单位
    /// **所有图层都以整像素步进移动**——不会出现「地物亚像素抖动 vs 地形平滑」
    /// 的相对运动（那种差异会让人眼把矿田看成在涨缩）。
    pub fn iso(&self) -> crate::art::IsoCam {
        let k = self.zoom / 64.0;
        let hw = crate::art::HW * k;
        let hh = crate::art::HH * k;
        let tx = (self.x - self.y) * hw;
        let ty = (self.x + self.y) * hh;
        let fx = tx - tx.floor();
        let fy = ty - ty.floor();
        crate::art::IsoCam { cx: self.x, cy: self.y, zoom: self.zoom, off: (fx, fy) }
    }

    /// 屏幕像素 → 世界格（浮点）。等轴：反解 2:1 投影。
    pub fn screen_to_world(&self, screen: (f32, f32), px: f32, py: f32) -> (f32, f32) {
        self.iso().unproject(screen, px, py)
    }

    /// 世界格（浮点）→ 屏幕像素。
    pub fn world_to_screen(&self, screen: (f32, f32), wx: f32, wy: f32) -> (f32, f32) {
        self.iso().project(screen, wx, wy, 0.0)
    }

    /// 当前视口的世界格包围盒（x0, y0, x1, y1）：四角反投影取极值。
    pub fn view_world_rect(&self, screen: (f32, f32)) -> (f32, f32, f32, f32) {
        let mut x0 = f32::MAX;
        let mut y0 = f32::MAX;
        let mut x1 = f32::MIN;
        let mut y1 = f32::MIN;
        for (px, py) in [
            (0.0, 0.0),
            (screen.0, 0.0),
            (0.0, screen.1),
            (screen.0, screen.1),
            (screen.0 / 2.0, 0.0),
            (screen.0 / 2.0, screen.1),
        ] {
            let (wx, wy) = self.screen_to_world(screen, px, py);
            x0 = x0.min(wx);
            y0 = y0.min(wy);
            x1 = x1.max(wx);
            y1 = y1.max(wy);
        }
        (x0, y0, x1, y1)
    }

    /// 屏幕像素平移（方向键用：沿屏幕轴移动，视觉上不歪）。
    pub fn pan_screen(&mut self, dx_px: f32, dy_px: f32) {
        let mut iso = self.iso();
        iso.pan_px(dx_px, dy_px);
        self.x = iso.cx;
        self.y = iso.cy;
    }

    /// 相机中心钳进地图范围（等轴下按地图包围盒放宽 —— 菱形四角会伸出）。
    pub fn clamp_to_map(&mut self, map_w: u32, map_h: u32, screen: (f32, f32)) {
        let w = map_w as f32;
        let h = map_h as f32;
        let (x0, y0, x1, y1) = self.view_world_rect(screen);
        let margin_x = (x1 - x0) / 2.0;
        let margin_y = (y1 - y0) / 2.0;
        self.x = self.x.clamp(-margin_x * 0.5, w + margin_x * 0.5);
        self.y = self.y.clamp(-margin_y * 0.5, h + margin_y * 0.5);
    }
}

/// 单位朝向（渲染用）：从相邻两帧位置差推导 8 方向下标；静止保持上次朝向。
///
/// 下标口径 = [`protocol::facing8`]（0=+x 东、1=东南 … 7=东北），与精灵图集的列号
/// 一一对应。**必须用同一个函数**：早先这里是手写的 `atan2` + 偏转，实际是个镜像
/// 映射（+x 被映射到第 6 列），车体会横着开——`facing8` 是唯一正确口径。
#[derive(Debug, Default, Clone)]
pub struct Facings {
    last: std::collections::BTreeMap<EntityId, (i64, i64)>,
    dir: std::collections::BTreeMap<EntityId, u8>,
}

impl Facings {
    /// 返回该实体的 8 方向下标（0=e, 1=se, 2=s, 3=sw, 4=w, 5=nw, 6=n, 7=ne）。
    #[allow(dead_code)]
    pub fn update(&mut self, id: EntityId, x: i64, y: i64) -> u8 {
        let prev = self.last.insert(id, (x, y));
        if let Some((px, py)) = prev {
            let (dx, dy) = (x - px, y - py);
            if dx != 0 || dy != 0 {
                self.dir.insert(id, protocol::facing8(dx, dy));
            }
        }
        *self.dir.get(&id).unwrap_or(&0)
    }

    /// 只读当前朝向（不更新位置）。
    pub fn peek(&self, id: EntityId) -> u8 {
        *self.dir.get(&id).unwrap_or(&0)
    }

    /// 每帧喂一遍位置（实体可能静止 → 保持上次朝向）；同时返回本帧是否真的移动了。
    pub fn observe_motion(&mut self, id: EntityId, x: i64, y: i64) -> (u8, bool) {
        let prev = self.last.insert(id, (x, y));
        let moved = match prev {
            Some((px, py)) => {
                let (dx, dy) = (x - px, y - py);
                if dx != 0 || dy != 0 {
                    self.dir.insert(id, protocol::facing8(dx, dy));
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        (*self.dir.get(&id).unwrap_or(&0), moved)
    }

    /// 每帧喂一遍位置（实体可能静止 → 保持上次朝向）。
    #[allow(dead_code)]
    pub fn observe(&mut self, id: EntityId, x: i64, y: i64) -> u8 {
        self.observe_motion(id, x, y).0
    }

    /// PF10：新观察帧到达时清掉已消失实体，避免缓存无限增长。
    pub fn retain(&mut self, alive: &std::collections::BTreeSet<EntityId>) {
        self.last.retain(|id, _| alive.contains(id));
        self.dir.retain(|id, _| alive.contains(id));
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.last.len().max(self.dir.len())
    }
}

/// 炮塔朝向缓存（渲染用）：观察面**只在有目标时**下发 `turret`，没目标就沿用上次。
///
/// 与 [`Facings`] 分开：车体朝向来自位移（引擎不管），炮塔朝向来自瞄准
/// （引擎按攻击目标算）。两个缓存互不影响，所以「车体赶路、炮塔索敌」成立。
#[derive(Debug, Default, Clone)]
pub struct Turrets {
    dir: std::collections::BTreeMap<EntityId, u8>,
}

impl Turrets {
    /// 喂一遍观察面（`aim = None` 表示这一帧没瞄准谁 → 保持上次）。
    pub fn observe(&mut self, id: EntityId, aim: Option<u8>) -> u8 {
        if let Some(a) = aim {
            self.dir.insert(id, a % 8);
        }
        *self.dir.get(&id).unwrap_or(&0)
    }

    /// 只读当前炮塔朝向。
    pub fn peek(&self, id: EntityId) -> u8 {
        *self.dir.get(&id).unwrap_or(&0)
    }

    /// PF10：新观察帧到达时清掉已消失实体。
    pub fn retain(&mut self, alive: &std::collections::BTreeSet<EntityId>) {
        self.dir.retain(|id, _| alive.contains(id));
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.dir.len()
    }
}

/// 屏幕像素 → 逻辑格（[`GridPos`]，格 = 世界坐标 `COORD_SCALE` 口径的整格）。
pub fn screen_to_grid(cam: &Camera, screen: (f32, f32), px: f32, py: f32) -> GridPos {
    let (wx, wy) = cam.screen_to_world(screen, px, py);
    GridPos { x: wx.floor() as i32, y: wy.floor() as i32 }
}

/// 条目占地（查不到条目保守 1×1，与引擎 `can_place` 同口径）。
pub fn footprint(rules: &Ruleset, kind: u32) -> (u32, u32) {
    rules.items.get(&kind).map(|d| d.footprint).unwrap_or((1, 1))
}

/// 实体的占地格矩形（x, y, w, h；`pos` = 占地矩形左上角定点坐标）。
pub fn entity_cells(rules: &Ruleset, e: &EntityView) -> (i64, i64, i64, i64) {
    let (fw, fh) = footprint(rules, e.kind);
    (
        e.pos_x.div_euclid(COORD_SCALE),
        e.pos_y.div_euclid(COORD_SCALE),
        i64::from(fw),
        i64::from(fh),
    )
}

/// 命中测试：世界格点下的实体（id 大者在上 = 后绘先选，确定性取序）。
///
/// C2：优先使用**显示坐标** `disp`（与渲染/悬停一致），缺失时回退权威坐标。
pub fn pick_at<'a>(
    rules: &Ruleset,
    entities: &'a [EntityView],
    disp: Option<&BTreeMap<EntityId, (f32, f32)>>,
    wx: f32,
    wy: f32,
) -> Option<&'a EntityView> {
    entities.iter().rev().find(|e| {
        let (fw, fh) = footprint(rules, e.kind);
        let (gx, gy) = disp
            .and_then(|d| d.get(&e.id).copied())
            .unwrap_or_else(|| {
                (
                    e.pos_x.div_euclid(COORD_SCALE) as f32,
                    e.pos_y.div_euclid(COORD_SCALE) as f32,
                )
            });
        wx >= gx && wx < gx + fw as f32 && wy >= gy && wy < gy + fh as f32
    })
}

/// 边缘滚屏方向：指针贴边（`EDGE_BAND` 像素内）返回 `(-1|0|1, -1|0|1)`。
/// `+x` = 相机向右（露出右侧地图），`+y` = 相机向下。
pub fn edge_scroll(mx: f32, my: f32, screen: (f32, f32)) -> (f32, f32) {
    let (w, h) = screen;
    let mut dx = 0.0;
    let mut dy = 0.0;
    if mx <= EDGE_BAND {
        dx = -1.0;
    } else if mx >= w - EDGE_BAND {
        dx = 1.0;
    }
    if my <= EDGE_BAND {
        dy = -1.0;
    } else if my >= h - EDGE_BAND {
        dy = 1.0;
    }
    (dx, dy)
}

/// 边缘滚屏触发带宽（像素）。
pub const EDGE_BAND: f32 = 8.0;
/// 指针贴边但超过这么久没有移动 → 判定指针已移出窗口/失焦，停止边缘滚屏。
pub const EDGE_IDLE_SECS: f64 = 1.5;

/// 只有「最近 [`EDGE_IDLE_SECS`] 内有过鼠标移动」或「指针不贴边」时才允许边缘滚屏。
/// 通用规则（不引入平台 API）：指针离开窗口后坐标停住，1.5 秒后自动停止滚动。
pub fn edge_scroll_allowed(last_move_secs: f64, now_secs: f64, at_edge: bool) -> bool {
    !at_edge || now_secs - last_move_secs < EDGE_IDLE_SECS
}

/// 等轴下的**屏幕空间**框选：实体在屏幕上的包围盒与拖拽矩形相交 → 选中。
///
/// 为什么不用「四角反投影取世界包围盒」：等轴 2:1 投影把屏幕矩形映射成世界里的
/// **菱形**，取其包围盒会额外框进视觉上在框外的单位；而只取两个对角点更糟——
/// 会退化成一条细对角带（这正是「框选框不住一堆散开单位」的成因）。
/// 屏幕空间求交 = 与眼睛所见一致。
/// 实体包围盒 = 占地四角投影（`z = 0`）再向上扩到立绘高度（`z = 0.5` 单位 /
/// `z = 1.6` 建筑），这样框住立绘上半身也能选中。
pub fn select_screen_rect(
    camera: &Camera,
    screen: (f32, f32),
    rules: &Ruleset,
    entities: &[EntityView],
    owner: PlayerId,
    rect: (f32, f32, f32, f32),
    disp: Option<&BTreeMap<EntityId, (f32, f32)>>,
) -> Vec<EntityId> {
    let (rx0, ry0, rx1, ry1) = rect;
    let mut units: Vec<EntityId> = Vec::new();
    let mut buildings: Vec<EntityId> = Vec::new();
    for e in entities.iter().filter(|e| e.owner == owner) {
        let (fw, fh) = footprint(rules, e.kind);
        let (x, y) = disp
            .and_then(|d| d.get(&e.id).copied())
            .unwrap_or_else(|| {
                (
                    e.pos_x.div_euclid(COORD_SCALE) as f32,
                    e.pos_y.div_euclid(COORD_SCALE) as f32,
                )
            });
        let is_unit = rules
            .items
            .get(&e.kind)
            .map(|d| !d.is_structure())
            .unwrap_or(true);
        let top_z = if is_unit { 0.5 } else { 1.6 };
        let (mut sx0, mut sy0, mut sx1, mut sy1) =
            (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        let (w, h) = (fw as f32, fh as f32);
        let corners = [
            (x, y),
            (x + w, y),
            (x, y + h),
            (x + w, y + h),
        ];
        for z in [0.0, top_z] {
            for (gx, gy) in corners {
                let (px, py) = camera.iso().project(screen, gx, gy, z);
                sx0 = sx0.min(px);
                sy0 = sy0.min(py);
                sx1 = sx1.max(px);
                sy1 = sy1.max(py);
            }
        }
        if sx0 < rx1 && rx0 < sx1 && sy0 < ry1 && ry0 < sy1 {
            if is_unit {
                units.push(e.id);
            } else {
                buildings.push(e.id);
            }
        }
    }
    // C2：框选优先单位（混编只选单位）；只框到建筑时保留建筑（红警行为）。
    let mut ids = if !units.is_empty() { units } else { buildings };
    ids.sort_unstable();
    ids
}

/// 放置预览合法性（**渲染层提示**，非权威）：直接调用引擎唯一实现
/// [`engine::placement_check`]（边界 + walk/build + 矿格禁建 + 实体碰撞 +
/// 己方建造范围），客户端不再维护同构副本（审查 D8 / Task C7）。
/// 引擎 `Place` 应用阶段才是权威。
pub fn placement_ok(
    map: &MapData,
    rules: &Ruleset,
    entities: &[EntityView],
    owner: PlayerId,
    item: ItemId,
    at: &GridPos,
) -> bool {
    placement_ok_with_ore(map, rules, entities, owner, item, at, &map.ore)
}

/// 同 [`placement_ok`]，但矿格储量取**当前观察面**的矿量切片（采空后可变可建）。
pub fn placement_ok_with_ore(
    map: &MapData,
    rules: &Ruleset,
    entities: &[EntityView],
    owner: PlayerId,
    item: ItemId,
    at: &GridPos,
    ore: &[u32],
) -> bool {
    let occupants = entities.iter().map(|e| {
        (
            e.owner,
            e.kind,
            GridPos {
                x: e.pos_x.div_euclid(COORD_SCALE) as i32,
                y: e.pos_y.div_euclid(COORD_SCALE) as i32,
            },
        )
    });
    let ore_at = |x: i32, y: i32| -> u32 {
        if x < 0 || y < 0 || x as u32 >= map.w || y as u32 >= map.h {
            0
        } else {
            ore.get(y as usize * map.w as usize + x as usize).copied().unwrap_or(0)
        }
    };
    engine::placement_check(map, rules, occupants, &ore_at, owner, item, *at).is_ok()
}

/// 建造菜单行（屏幕像素矩形 + 条目）。
pub fn menu_rows(rules: &Ruleset) -> Vec<(ItemId, (f32, f32, f32, f32))> {
    rules
        .items
        .keys()
        .enumerate()
        .map(|(i, &item)| {
            (
                item,
                (MENU_X, MENU_Y + i as f32 * MENU_ROW_H, MENU_W, MENU_ROW_H - 2.0),
            )
        })
        .collect()
}

/// 右键拖动判定阈值（像素）：超过即视为「拖地图」，抬起不触发取消。
const RIGHT_DRAG_THRESHOLD: f32 = 5.0;

/// 双击判定用的时间源。测试环境没有初始化 macroquad，`get_time()` 会 panic；
/// 测试里固定返回 0（连续两次点击都算双击），生产路径仍用真实时钟。
#[cfg(test)]
fn now_secs() -> f64 {
    0.0
}

#[cfg(not(test))]
fn now_secs() -> f64 {
    macroquad::time::get_time()
}

fn hit(rect: (f32, f32, f32, f32), px: f32, py: f32) -> bool {
    px >= rect.0 && px < rect.0 + rect.2 && py >= rect.1 && py < rect.1 + rect.3
}

#[allow(dead_code)]
/// HUD 命中时把本帧的鼠标按下/抬起从世界输入里剔除（C1：HUD 不穿透到世界）。
/// `hud_hit` 由调用方按事件坐标与 [`crate::ui::hud_hit`] 计算（拖动中抬起除外由调用方控制）。
pub fn filter_world_events(events: Vec<Ev>, hud_hit: bool) -> Vec<Ev> {
    if !hud_hit {
        return events;
    }
    events
        .into_iter()
        .filter(|ev| !matches!(ev, Ev::Down { .. } | Ev::Up { .. }))
        .collect()
}

/// 抽象输入事件（屏幕像素坐标；`main.rs` 从 macroquad 转发）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ev {
    /// 指针移动。
    Move(f32, f32),
    /// 按下（`right` = 右键）。
    Down { x: f32, y: f32, right: bool },
    /// 松开。
    Up { x: f32, y: f32, right: bool },
    /// 字母键（小写）。
    Key(char),
    /// 数字键 1..9（选编队）。
    Num(u8),
    /// Ctrl + 数字键（设编队）。
    CtrlNum(u8),
    /// Ctrl + A：全选己方作战单位。
    CtrlA,
    /// F10：投降。
    ResignKey,
    /// Esc：取消。
    Esc,
}

/// 输入层所需的观察面（纯数据，无渲染/无模拟）。
pub struct View<'a> {
    /// 可见实体（来自 [`protocol::Observation`]）。
    pub entities: &'a [EntityView],
    /// 本地装载的静态地图（放置预览/小地图用；协议不下发地图数据）。
    pub map: &'a MapData,
    /// **当前矿脉剩余储量**（行主序，来自观察面；采过的矿格会变 0）。
    /// 用于「点矿 → 派矿车去采」的判定（不能把矿车派去已采空的格）。
    pub ore: &'a [u32],
    /// 已完工待放置的建筑（权威 `Observation::pending_placement`）。
    pub pending: &'a [ItemId],
    /// 本地装载的规则表（占地/部署能力等显示口径）。
    pub rules: &'a Ruleset,
    /// 屏幕尺寸（宽, 高）。
    pub screen: (f32, f32),
    /// 实体显示坐标（渲染层平滑表）：拾取/框选优先用它，缺失回退权威坐标（C2）。
    pub disp: Option<&'a BTreeMap<EntityId, (f32, f32)>>,
}

impl View<'_> {
    /// 该格当前矿脉储量（越界 = 0）。
    pub fn ore_at(&self, c: &GridPos) -> u32 {
        if c.x < 0 || c.y < 0 {
            return 0;
        }
        let (x, y) = (c.x as u32, c.y as u32);
        if x >= self.map.w || y >= self.map.h {
            return 0;
        }
        self.ore
            .get(y as usize * self.map.w as usize + x as usize)
            .copied()
            .unwrap_or(0)
    }

    /// 该实体是不是矿车（`MineOre` 能力）。
    fn is_miner(&self, id: EntityId) -> bool {
        self.entities
            .iter()
            .find(|e| e.id == id)
            .and_then(|e| self.rules.items.get(&e.kind))
            .map(|d| d.mine_ore.is_some())
            .unwrap_or(false)
    }
}

/// 本地生产单（**渲染层账**）：本客户端已提交的 Build/Train。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueueEntry {
    /// 条目。
    pub item: ItemId,
    /// 类别（Build = Building、Train = Infantry/Vehicle）。
    pub category: ItemCategory,
    /// 提交时的观察 tick。
    pub issued_tick: u64,
    /// 提交时己方同 kind 实体数（完成收敛基线）。
    pub own_count0: u32,
}

/// 设置/音频状态（C10：从 [`UiState`] 拆出；应用侧仍可按原字段名访问）。
#[derive(Debug, Clone)]
pub struct SettingsState {
    /// 设置面板开（F2）。
    pub settings_open: bool,
    /// 游戏速度（千分比，1000 = 1×）。本地展示值；真正生效在宿主 pacing。
    pub speed_permille: u64,
    /// 设置面板里「退出游戏」是否已进入二次确认（防误触）。
    pub quit_armed: bool,
    /// 设置面板页签（0 = 游戏 / 1 = 音频）。
    pub settings_page: usize,
    /// 音频通道开关（设置 → 音频；默认开总音效与 EVA，**建造音默认关**）。
    pub audio_master: bool,
    pub audio_eva: bool,
    pub audio_build: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        SettingsState {
            settings_open: false,
            speed_permille: 1000,
            quit_armed: false,
            settings_page: 0,
            audio_master: true,
            audio_eva: true,
            audio_build: false,
        }
    }
}

/// 输入状态机 + 指令产出（`seq` 从 1 起严格递增）。
pub struct UiState {
    /// 右侧竖栏当前页签（0 建筑 / 1 步兵·防御 / 2 载具）。
    pub active_tab: usize,
    /// 席位。
    pub slot: PlayerId,
    /// 旁观（只读，永不发指令）。
    pub spectator: bool,
    /// 自己已出局（多席位模式）：显示失败/平局并停止发指令。
    pub defeated: Option<PlayerResultView>,
    /// 相机。
    pub camera: Camera,
    /// 指针位置（屏幕像素）。
    pub cursor: (f32, f32),
    /// 框选拖拽锚点。
    pub drag_from: Option<(f32, f32)>,
    /// 右键拖拽锚点（RA2 右键拖动 = 平移地图；按下即记，抬起判定点/拖）。
    pub right_drag_from: Option<(f32, f32)>,
    /// 右键是否已越过阈值（= 拖拽，抬起时不当作「取消选中」）。
    pub right_dragging: bool,
    /// 当前选择集（EntityId 升序）。
    pub selection: Vec<EntityId>,
    /// 编队（0 未用，1..9）。
    pub groups: [Vec<EntityId>; 10],
    /// 建造菜单开。
    pub menu_open: bool,
    /// 放置模式（Some = 放置中的条目）。
    pub placing: Option<ItemId>,
    /// 本地生产单（渲染层账）。
    pub queue: Vec<QueueEntry>,
    /// 状态栏文字（最近一次操作反馈）。
    pub status: String,
    /// 下一条指令 `seq`（从 1 起严格递增）。
    pub next_seq: u64,
    /// 最近观察 tick（指令 `tick` 对齐提示字段）。
    pub tick: u64,
    /// 设置/音频状态（C10 拆分）。
    pub settings: SettingsState,
    /// 玩家主动取消的待放置条目：`sync` 不再自动重开预览（否则取消立刻被撤销）。
    pub place_dismissed: Option<ItemId>,
    /// 上一次单击（时间, 实体 id）：双击 = 同一个建筑 0.35s 内点两下。
    pub last_click: Option<(f64, EntityId)>,
    /// 界面语言（状态栏文案按当前语言生成）。
    pub lang: Lang,
}

impl std::ops::Deref for UiState {
    type Target = SettingsState;
    fn deref(&self) -> &SettingsState {
        &self.settings
    }
}

impl std::ops::DerefMut for UiState {
    fn deref_mut(&mut self) -> &mut SettingsState {
        &mut self.settings
    }
}

impl UiState {
    /// 新状态：`seq` 从 1 起。
    pub fn new(slot: PlayerId, spectator: bool, camera: Camera) -> UiState {
        UiState {
            active_tab: 0,
            slot,
            spectator,
            defeated: None,
            camera,
            cursor: (0.0, 0.0),
            drag_from: None,
            right_drag_from: None,
            right_dragging: false,
            selection: Vec::new(),
            groups: Default::default(),
            menu_open: false,
            placing: None,
            queue: Vec::new(),
            status: String::new(),
            next_seq: 1,
            tick: 0,
            settings: SettingsState::default(),
            place_dismissed: None,
            last_click: None,
            lang: Lang::Zh,
        }
    }

    /// 维修/取消维修己方建筑（`on` = true 开始，false 取消）。
    pub fn set_repair(&mut self, building: EntityId, on: bool) -> Vec<PlayerCommand> {
        if self.spectator {
            return Vec::new();
        }
        self.status = l10n::fmt_lang(
            self.lang,
            if on { "status_repair_on" } else { "status_repair_off" },
            &[],
        );
        vec![self.cmd(CommandKind::Repair { building, on })]
    }

    /// 出售己方建筑（退 50% 折价）。
    pub fn sell(&mut self, building: EntityId) -> Vec<PlayerCommand> {
        if self.spectator {
            return Vec::new();
        }
        self.status = l10n::ui(self.lang, "status_sell").to_string();
        vec![self.cmd(CommandKind::Sell { building })]
    }

    /// 设置游戏速度（千分比，1000 = 1×）：只发一条 `SetSpeed`，宿主 pacing 生效。
    /// 旁观席位不发（只读）。
    pub fn set_speed(&mut self, permille: u64) -> Vec<PlayerCommand> {
        if self.spectator {
            return Vec::new();
        }
        self.speed_permille = permille;
        self.status = l10n::fmt_lang(
            self.lang,
            "status_speed",
            &[&format!("{:.2}", permille as f64 / 1000.0)],
        );
        vec![self.cmd(CommandKind::SetSpeed { permille })]
    }

    /// 每帧同步：更新指令对齐 tick + 本地生产单收敛（渲染层账）。
    ///
    /// 收敛口径 = **按实体出现**（kind 计数增量）：建筑放置成功后观察中出现新己方
    /// 该条目实体才算完成、清放置模式；`Place` 发出即销账会谎报（引擎静默拒不可见，
    /// 见 README 已知协议限制）。Task 22 协议补全后改读权威队列/待放置字段。
    pub fn sync(
        &mut self,
        tick: u64,
        entities: &[EntityView],
        pending: &[ItemId],
        rules: &Ruleset,
    ) {
        self.tick = tick;
        let _ = rules;
        let mut completed_building: Option<ItemId> = None;
        self.queue.retain(|q| {
            if tick.saturating_sub(q.issued_tick) > 1200 {
                return false;
            }
            let own_now = entities
                .iter()
                .filter(|e| e.owner == self.slot && e.kind == q.item)
                .count() as u32;
            if own_now > q.own_count0 {
                if q.category.is_structure() {
                    completed_building = Some(q.item);
                }
                return false;
            }
            true
        });
        let _ = completed_building;

        // 放置模式 = 权威 `pending_placement` 的镜像：
        // - 有完工待放置、且当前没在放置 → 自动进入预览（RA2 行为）
        // - 正在放置的条目已不在 pending（放置成功/被取消）→ 退出预览
        if self.placing.is_none() {
            if let Some(&item) = pending.first() {
                // 玩家取消过（右键/Esc）→ 不再自动重开预览；点图标可重新进入。
                if self.place_dismissed != Some(item) {
                    self.placing = Some(item);
                    self.status = l10n::ui(self.lang, "status_place_prompt").to_string();
                }
            }
        } else if let Some(cur) = self.placing {
            if !pending.contains(&cur) {
                self.placing = None;
            }
        }
        // 待放置条目消失（已放置/不存在）→ 解除取消记账。
        if let Some(d) = self.place_dismissed {
            if !pending.contains(&d) {
                self.place_dismissed = None;
            }
        }
        // C2：选择集/编队剔除已死亡或归属变化的实体（只保留当前己方存活实体）。
        let alive: std::collections::BTreeSet<EntityId> = entities
            .iter()
            .filter(|e| e.owner == self.slot)
            .map(|e| e.id)
            .collect();
        self.selection.retain(|id| alive.contains(id));
        for g in self.groups.iter_mut() {
            g.retain(|id| alive.contains(id));
        }
    }

    /// 构造一条席位指令（`seq` 严格递增；`tick` = 最近观察 tick 对齐提示）。
    fn cmd(&mut self, kind: CommandKind) -> PlayerCommand {
        let seq = self.next_seq;
        self.next_seq += 1;
        PlayerCommand { player: self.slot, seq, tick: self.tick, kind }
    }

    /// 主动投降指令（旁观/回放返回 `None`）。
    pub fn resign_cmd(&mut self) -> Option<PlayerCommand> {
        if self.spectator {
            None
        } else {
            Some(self.cmd(CommandKind::Resign))
        }
    }

    /// 处理一个输入事件，返回要发往引擎的指令（可能为空）。
    /// 旁观席位除相机外**永不**产出指令。
    pub fn on_event(&mut self, ev: Ev, view: &View) -> Vec<PlayerCommand> {
        match ev {
            Ev::Move(x, y) => {
                let (px, py) = self.cursor;
                self.cursor = (x, y);
                if !self.settings_open {
                if let Some((sx, sy)) = self.right_drag_from {
                    if !self.right_dragging
                        && ((x - sx).abs() > RIGHT_DRAG_THRESHOLD
                            || (y - sy).abs() > RIGHT_DRAG_THRESHOLD)
                    {
                        self.right_dragging = true;
                    }
                    if self.right_dragging {
                        // 地图跟手：向右拖 → 视图左移（像抓住地面拖动）
                        self.camera.pan_screen(-(x - px), -(y - py));
                        self.camera.clamp_to_map(view.map.w, view.map.h, view.screen);
                    }
                }
                }
                Vec::new()
            }
            Ev::Down { x, y, right } => self.on_down(view, x, y, right),
            Ev::Up { x, y, right: false } => self.on_up(view, x, y),
            Ev::Up { x, y, right: true } => self.on_right_up(view, x, y),
            Ev::Key('b') => {
                if self.spectator {
                    self.status = l10n::ui(self.lang, "spectator").to_string();
                    return Vec::new();
                }
                self.menu_open = !self.menu_open;
                self.status = l10n::ui(
                    self.lang,
                    if self.menu_open { "status_build_menu_open" } else { "status_build_menu_closed" },
                )
                .to_string();
                Vec::new()
            }
            Ev::Key('d') => {
                if self.spectator {
                    self.status = l10n::ui(self.lang, "spectator").to_string();
                    return Vec::new();
                }
                self.deploy(view)
            }
            Ev::Key('s') => self.stop(),
            Ev::Key(_) => Vec::new(),
            Ev::Esc => {
                if let Some(item) = self.placing.take() {
                    self.place_dismissed = Some(item);
                    self.status = l10n::ui(self.lang, "cancelled").to_string();
                } else if self.menu_open {
                    self.menu_open = false;
                    self.status = l10n::ui(self.lang, "status_build_menu_closed").to_string();
                } else if !self.selection.is_empty() {
                    self.selection.clear();
                    self.status = l10n::ui(self.lang, "status_selection_cleared").to_string();
                } else {
                    // 没有可取消的东西 → 打开设置面板（里面有「退出游戏」）。
                    self.settings_open = true;
                    self.quit_armed = false;
                    self.status = l10n::ui(self.lang, "status_settings_hint").to_string();
                }
                Vec::new()
            }
            Ev::ResignKey => {
                if self.spectator {
                    self.status = l10n::ui(self.lang, "spectator").to_string();
                    return Vec::new();
                }
                self.status = l10n::ui(self.lang, "status_resign").to_string();
                vec![self.cmd(CommandKind::Resign)]
            }
            Ev::Num(n) => {
                let ids = self.groups[n as usize].clone();
                self.selection = ids
                    .into_iter()
                    .filter(|id| {
                        view.entities
                            .iter()
                            .any(|e| e.id == *id && e.owner == self.slot)
                    })
                    .collect();
                self.status = l10n::fmt_lang(
                    self.lang,
                    "status_group_sel",
                    &[&n.to_string(), &self.selection.len().to_string()],
                );
                Vec::new()
            }
            Ev::CtrlNum(n) => {
                self.groups[n as usize] = self.selection.clone();
                self.status = l10n::fmt_lang(
                    self.lang,
                    "status_group_set",
                    &[&n.to_string(), &self.selection.len().to_string()],
                );
                Vec::new()
            }
            Ev::CtrlA => self.select_all_army(view),
        }
    }

    fn on_down(&mut self, view: &View, x: f32, y: f32, right: bool) -> Vec<PlayerCommand> {
        self.cursor = (x, y);
        // 右键先记锚点：抬起时若没拖动才当作「取消选中/退出放置」。
        // （旁观只读，但**平移地图**仍允许——相机不是指令。）
        // 设置面板打开时（模态）不拖地图，避免在弹窗上误操作。
        if right {
            if !self.settings_open {
                self.right_drag_from = Some((x, y));
                self.right_dragging = false;
            }
            return Vec::new();
        }
        if self.spectator {
            self.status = l10n::ui(self.lang, "spectator").to_string();
            return Vec::new();
        }
        // 建造菜单点条目。
        if self.menu_open {
            for (item, rect) in menu_rows(view.rules) {
                if hit(rect, x, y) {
                    return self.on_pick_item(view, item);
                }
            }
        }
        // 放置模式：点格尝试放置（非法 = 红框拒绝，不发指令）。
        // **发 Place 后保留放置模式**：引擎对未建成/无待放置条目的 `Place` 静默拒
        //（无回执），销账会谎报——保留预览供重试，观察出现新己方实体才收敛（`sync`）。
        if let Some(item) = self.placing {
            let at = screen_to_grid(&self.camera, view.screen, x, y);
            if placement_ok_with_ore(
                view.map,
                view.rules,
                view.entities,
                self.slot,
                item,
                &at,
                view.ore,
            ) {
                self.status = l10n::fmt_lang(
                    self.lang,
                    "status_place_sent",
                    &[&item.to_string(), &at.x.to_string(), &at.y.to_string()],
                );
                return vec![self.cmd(CommandKind::Place { item, at })];
            }
            self.status = l10n::fmt_lang(
                self.lang,
                "status_place_invalid",
                &[&item.to_string(), &at.x.to_string(), &at.y.to_string()],
            );
            return Vec::new();
        }
        // 起框选。
        self.drag_from = Some((x, y));
        Vec::new()
    }

    fn on_up(&mut self, view: &View, x: f32, y: f32) -> Vec<PlayerCommand> {
        let Some((ax, ay)) = self.drag_from.take() else { return Vec::new() };
        if (x - ax).abs() < 5.0 && (y - ay).abs() < 5.0 {
            // 单击（非拖拽）：点到己方 → 选中；否则 = 对当前选择**下令**（左键移动/攻击）。
            let (wx, wy) = self.camera.screen_to_world(view.screen, x, y);
            match pick_at(view.rules, view.entities, view.disp, wx, wy) {
                Some(e) if e.owner == self.slot => {
                    let now = now_secs();
                    let double = matches!(
                        self.last_click,
                        Some((t, id)) if id == e.id && now - t < 0.35
                    );
                    self.last_click = Some((now, e.id));
                    self.selection = vec![e.id];
                    // 双击己方**生产建筑** → 设为该类别的主生产建筑。
                    let produces = view.rules.items.get(&e.kind).and_then(|d| d.produces);
                    if double {
                        if produces.is_some() {
                            self.status = l10n::ui(self.lang, "status_primary_producer").to_string();
                            return vec![self.cmd(CommandKind::SetPrimaryProducer {
                                building: e.id,
                            })];
                        }
                        // 双击单位/非生产建筑：选中屏幕内全部同类。
                        let rect = (0.0, 0.0, view.screen.0, view.screen.1);
                        let ids: Vec<EntityId> = select_screen_rect(
                            &self.camera,
                            view.screen,
                            view.rules,
                            view.entities,
                            self.slot,
                            rect,
                            view.disp,
                        )
                        .into_iter()
                        .filter(|id| {
                            view.entities.iter().any(|x| x.id == *id && x.kind == e.kind)
                        })
                        .collect();
                        self.selection = ids;
                        self.status = l10n::fmt_lang(
                            self.lang,
                            "status_selected_same",
                            &[&self.selection.len().to_string()],
                        );
                        return Vec::new();
                    }
                    self.status =
                        l10n::fmt_lang(self.lang, "status_selected", &[&e.id.to_string()]);
                    return Vec::new();
                }
                _ => {}
            }
            if !self.selection.is_empty() {
                return self.order_at(view, x, y);
            }
            self.selection.clear();
            self.status = l10n::ui(self.lang, "status_cleared").to_string();
            return Vec::new();
        } else {
            // 框选在**屏幕空间**求交（等轴下反投影取世界矩形会退化成细对角带）。
            let rect = (ax.min(x), ay.min(y), ax.max(x), ay.max(y));
            self.selection = select_screen_rect(
                &self.camera,
                view.screen,
                view.rules,
                view.entities,
                self.slot,
                rect,
                view.disp,
            );
        }
        self.status = l10n::fmt_lang(
            self.lang,
            "status_selected_units",
            &[&self.selection.len().to_string()],
        );
        Vec::new()
    }

    /// 对当前选择下令：敌方 → 全体攻击；空地 → 移动（多单位自动散开目标格）。
    fn order_at(&mut self, view: &View, x: f32, y: f32) -> Vec<PlayerCommand> {
        // C2：选择集为空绝不能发指令（也不应改动状态栏）。
        if self.selection.is_empty() {
            return Vec::new();
        }
        let (wx, wy) = self.camera.screen_to_world(view.screen, x, y);
        if let Some(e) = pick_at(view.rules, view.entities, view.disp, wx, wy) {
            if e.owner != self.slot {
                self.status =
                    l10n::fmt_lang(self.lang, "status_attack", &[&e.id.to_string()]);
                return vec![self.cmd(CommandKind::Attack {
                    units: self.selection.clone(),
                    target: e.id,
                })];
            }
        }
        let to = screen_to_grid(&self.camera, view.screen, x, y);
        // 采矿指令：选中里有矿车，且点在**还有矿**的格上 → `Mine { target }`
        // （引擎语义：指定矿区，矿车解除接管、直奔该格开采；不可达则回自动寻矿）。
        // 混合选择时矿车去采矿、其它单位照常散开 Move。
        let (miners, others): (Vec<EntityId>, Vec<EntityId>) = self
            .selection
            .iter()
            .copied()
            .partition(|id| view.is_miner(*id));
        if !miners.is_empty() && view.ore_at(&to) > 0 {
            let mut out =
                vec![self.cmd(CommandKind::Mine { units: miners.clone(), target: Some(to.clone()) })];
            if !others.is_empty() {
                let cells = self.formation_cells(view, to.clone(), others.len());
                for (id, cell) in others.into_iter().zip(cells) {
                    out.push(self.cmd(CommandKind::Move { units: vec![id], to: cell }));
                }
            }
            self.status = l10n::fmt_lang(
                self.lang,
                "status_miner_go",
                &[&to.x.to_string(), &to.y.to_string()],
            );
            return out;
        }
        if self.selection.len() <= 1 {
            self.status = l10n::fmt_lang(
                self.lang,
                "status_move_to",
                &[&to.x.to_string(), &to.y.to_string()],
            );
            return vec![self.cmd(CommandKind::Move { units: self.selection.clone(), to: to.clone() })];
        }
        // 多单位：每人一个**不同**目标格（环扫散开，避免叠在一点）。
        let cells = self.formation_cells(view, to.clone(), self.selection.len());
        self.status = l10n::fmt_lang(
            self.lang,
            "status_move_units",
            &[
                &self.selection.len().to_string(),
                &to.x.to_string(),
                &to.y.to_string(),
            ],
        );
        let ids = self.selection.clone();
        let mut out = Vec::with_capacity(ids.len());
        for (id, cell) in ids.into_iter().zip(cells) {
            out.push(self.cmd(CommandKind::Move { units: vec![id], to: cell }));
        }
        out
    }

    /// 散开目标格：以 `to` 为中心按切比雪夫环扫，取可走且未被实体占用的格。
    fn formation_cells(&self, view: &View, to: GridPos, n: usize) -> Vec<GridPos> {
        let mut out = Vec::with_capacity(n);
        for r in 0..=8i32 {
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dy.abs()) != r {
                        continue;
                    }
                    let c = GridPos { x: to.x + dx, y: to.y + dy };
                    if self.cell_free(view, c.clone()) {
                        out.push(c);
                        if out.len() == n {
                            return out;
                        }
                    }
                }
            }
        }
        out
    }

    fn cell_free(&self, view: &View, c: GridPos) -> bool {
        let (w, h) = (view.map.w as i64, view.map.h as i64);
        if c.x < 0 || c.y < 0 || i64::from(c.x) >= w || i64::from(c.y) >= h {
            return false;
        }
        let idx = c.y as usize * view.map.w as usize + c.x as usize;
        if view.map.walk.get(idx).copied().unwrap_or(1) == 0 {
            return false;
        }
        !view.entities.iter().any(|e| {
            let (ex, ey, ew, eh) = entity_cells(view.rules, e);
            i64::from(c.x) >= ex && i64::from(c.x) < ex + ew
                && i64::from(c.y) >= ey && i64::from(c.y) < ey + eh
        })
    }

    /// 兜底：右键抬起事件丢失（在窗口外松开、失焦）时清拖拽状态，
    /// 否则「鼠标一动地图就跟着跑」。
    pub fn abort_right_drag(&mut self) {
        self.right_drag_from = None;
        self.right_dragging = false;
    }

    /// 右键抬起：拖动过 = 只是平移地图；没拖动 = 原有的「取消」语义。
    fn on_right_up(&mut self, view: &View, x: f32, y: f32) -> Vec<PlayerCommand> {
        if self.settings_open {
            self.right_drag_from = None;
            self.right_dragging = false;
            return Vec::new();
        }
        let Some((sx, sy)) = self.right_drag_from.take() else {
            return Vec::new();
        };
        let dragged = self.right_dragging
            || (x - sx).abs() > RIGHT_DRAG_THRESHOLD
            || (y - sy).abs() > RIGHT_DRAG_THRESHOLD;
        self.right_dragging = false;
        self.cursor = (x, y);
        if dragged {
            return Vec::new();
        }
        self.on_right(view)
    }

    fn on_right(&mut self, _view: &View) -> Vec<PlayerCommand> {
        if let Some(item) = self.placing.take() {
            self.place_dismissed = Some(item);
            self.status = l10n::ui(self.lang, "status_place_canceled").to_string();
            return Vec::new();
        }
        if self.menu_open {
            self.menu_open = false;
            self.status = l10n::ui(self.lang, "status_build_menu_closed").to_string();
            return Vec::new();
        }
        if !self.selection.is_empty() {
            self.selection.clear();
            self.status = l10n::ui(self.lang, "status_selection_cleared").to_string();
        }
        Vec::new()
    }

    /// 右键侧栏图标：取消该条目所属类别的最后一条生产（退款按剩余进度）。
    #[allow(dead_code)]
    pub fn cancel_item(&mut self, view: &View, item: ItemId) -> Vec<PlayerCommand> {
        self.cancel_item_rules(view.rules, item)
    }

    /// 同 [`Self::cancel_item`]，输入只需规则表（供 `hud_input` 无 `View` 调用）。
    pub fn cancel_item_rules(&mut self, rules: &Ruleset, item: ItemId) -> Vec<PlayerCommand> {
        let Some(def) = rules.items.get(&item) else { return Vec::new() };
        let category = match def.category {
            ItemCategory::Building => protocol::ProductionCategory::Building,
            ItemCategory::Defense => protocol::ProductionCategory::Defense,
            ItemCategory::Infantry => protocol::ProductionCategory::Infantry,
            ItemCategory::Vehicle => protocol::ProductionCategory::Vehicle,
        };
        self.status = l10n::ui(self.lang, "status_cancel_production").to_string();
        vec![self.cmd(CommandKind::CancelProduction { category })]
    }

    /// 从侧栏图标选条目（与 `B` 菜单同一路径：建筑→放置模式，单位→入队）。
    #[allow(dead_code)]
    pub fn pick_item(&mut self, view: &View, item: ItemId) -> Vec<PlayerCommand> {
        self.on_pick_item(view, item)
    }

    /// 同 [`Self::pick_item`]，输入只需观察面 + 规则表（供 `hud_input` 调用）。
    pub fn pick_item_obs(
        &mut self,
        obs: &Observation,
        rules: &Ruleset,
        item: ItemId,
    ) -> Vec<PlayerCommand> {
        self.pick_item_raw(rules, &obs.entities, &obs.pending_placement, item)
    }

    fn on_pick_item(&mut self, view: &View, item: ItemId) -> Vec<PlayerCommand> {
        self.pick_item_raw(view.rules, view.entities, view.pending, item)
    }

    fn pick_item_raw(
        &mut self,
        rules: &Ruleset,
        entities: &[EntityView],
        pending: &[ItemId],
        item: ItemId,
    ) -> Vec<PlayerCommand> {
        let Some(def) = rules.items.get(&item) else { return Vec::new() };
        match def.category {
            ItemCategory::Building | ItemCategory::Defense => {
                // 已完工待放置 → 点图标 = **重新进入放置预览**（绿色方格）。
                if pending.contains(&item) {
                    self.menu_open = false;
                    self.placing = Some(item);
                    self.place_dismissed = None;
                    self.status = l10n::ui(self.lang, "status_place_pick").to_string();
                    return Vec::new();
                }
                // Build → 只入生产队列。**放置模式由权威 `pending_placement` 驱动**：
                // 完工后 `sync` 自动进入预览，再点地图才发 `Place`（RA 的流程）。
                self.menu_open = false;
                if self.placing.is_some() {
                    self.status = l10n::ui(self.lang, "status_place_first").to_string();
                    return Vec::new();
                }
                self.status = l10n::fmt_lang(
                    self.lang,
                    "status_build_started",
                    &[&item.to_string(), &def.cost.to_string()],
                );
                let count0 = entities
                    .iter()
                    .filter(|e| e.owner == self.slot && e.kind == item)
                    .count() as u32;
                self.queue.push(QueueEntry {
                    item,
                    category: def.category,
                    issued_tick: self.tick,
                    own_count0: count0,
                });
                vec![self.cmd(CommandKind::Build { item })]
            }
            cat => {
                self.menu_open = false;
                self.status = l10n::fmt_lang(
                    self.lang,
                    "status_train_item",
                    &[&item.to_string(), &def.cost.to_string()],
                );
                let count0 = entities
                    .iter()
                    .filter(|e| e.owner == self.slot && e.kind == item)
                    .count() as u32;
                self.queue.push(QueueEntry {
                    item,
                    category: cat,
                    issued_tick: self.tick,
                    own_count0: count0,
                });
                vec![self.cmd(CommandKind::Train { item })]
            }
        }
    }

    /// S = 停止：选中单位发一条 `Stop`（清移动/攻击目标）。
    /// 旁观只读、设置面板打开、空选中都不发。
    fn stop(&mut self) -> Vec<PlayerCommand> {
        if self.spectator || self.settings_open || self.selection.is_empty() {
            return Vec::new();
        }
        self.status = l10n::fmt_lang(
            self.lang,
            "status_stop_units",
            &[&self.selection.len().to_string()],
        );
        vec![self.cmd(CommandKind::Stop { units: self.selection.clone() })]
    }

    /// Ctrl+A = 全选己方作战单位（带武器；不含矿车/建筑/敌方）。
    fn select_all_army(&mut self, view: &View) -> Vec<PlayerCommand> {
        if self.spectator || self.settings_open {
            return Vec::new();
        }
        let mut ids: Vec<EntityId> = view
            .entities
            .iter()
            .filter(|e| e.owner == self.slot)
            .filter(|e| {
                view.rules
                    .items
                    .get(&e.kind)
                    .and_then(|d| d.weapon.as_ref())
                    .is_some()
            })
            .map(|e| e.id)
            .collect();
        ids.sort_unstable();
        self.selection = ids;
        self.status = l10n::fmt_lang(
            self.lang,
            "status_selected_combat",
            &[&self.selection.len().to_string()],
        );
        Vec::new()
    }

    /// 部署选中的可部署单位（每单位一条 `Deploy`；引擎侧单实体指令）。
    fn deploy(&mut self, view: &View) -> Vec<PlayerCommand> {
        let units: Vec<EntityId> = self
            .selection
            .iter()
            .copied()
            .filter(|id| {
                view.entities
                    .iter()
                    .any(|e| e.id == *id && e.owner == self.slot)
            })
            .filter(|id| {
                view.entities
                    .iter()
                    .find(|e| e.id == *id)
                    .and_then(|e| view.rules.items.get(&e.kind))
                    .map(|d| d.can_deploy)
                    .unwrap_or(false)
            })
            .collect();
        if units.is_empty() {
            self.status = l10n::ui(self.lang, "status_no_deployable").to_string();
            return Vec::new();
        }
        self.status = l10n::fmt_lang(
            self.lang,
            "status_deploy",
            &[&units.len().to_string()],
        );
        units.into_iter().map(|unit| self.cmd(CommandKind::Deploy { unit })).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ruleset::ItemDef;
    use std::collections::BTreeMap;

    fn item(id: ItemId, category: ItemCategory, can_deploy: bool) -> (ItemId, ItemDef) {
        (
            id,
            ItemDef {
                footprint: (2, 2),
                hp: 100,
                cost: 100,
                power: 0,
                can_deploy,
                produces_conyard: can_deploy,
                is_conyard: false,
                category,
                produces: None,
                build_time: 1,
                speed: 0,
                weapon: None,
                armor_permille: 1000,
                is_refinery: false,
                mine_ore: None,
                requires: None,
            },
        )
    }

    /// 6×6 夹具地图：全可走可建，仅 (0,0) 不可走。
    fn map() -> MapData {
        let mut walk = vec![1u8; 36];
        walk[0] = 0;
        MapData {
            w: 6,
            h: 6,
            walk,
            build: vec![1u8; 36],
            ore: vec![0u32; 36],
            ore_regen_per_tick: 0,
            initial: Vec::new(),
        }
    }

    fn rules() -> Ruleset {
        let mut items = BTreeMap::new();
        items.insert(1u32, item(1, ItemCategory::Vehicle, true).1);
        items.insert(2u32, item(2, ItemCategory::Building, false).1);
        items.insert(3u32, item(3, ItemCategory::Infantry, false).1);
        // 矿车（`MineOre` 能力）——「点矿派矿车」用例用。
        let mut miner = item(5, ItemCategory::Vehicle, false).1;
        miner.mine_ore = Some(engine::ruleset::MineOreDef { capacity: 500, amount_per_tick: 25 });
        items.insert(5u32, miner);
        Ruleset { items, ..Ruleset::default() }
    }

    fn weapon() -> engine::ruleset::WeaponDef {
        engine::ruleset::WeaponDef { damage: 1, range: 1, cooldown_ticks: 1 }
    }

    /// 带武器规则：1（载具）与 3（步兵）能打；5（矿车）/2（建筑）不能打。
    fn armed_rules() -> Ruleset {
        let mut r = rules();
        r.items.get_mut(&1).unwrap().weapon = Some(weapon());
        r.items.get_mut(&3).unwrap().weapon = Some(weapon());
        r
    }

    /// 兵营规则：建筑 2 产出步兵（双击设主生产建筑用例）。
    fn barracks_rules() -> Ruleset {
        let mut r = rules();
        r.items.get_mut(&2).unwrap().produces = Some(ItemCategory::Infantry);
        r
    }

    fn ent(id: EntityId, owner: PlayerId, kind: u32, cx: i64, cy: i64) -> EntityView {
        EntityView {
            id,
            owner,
            kind,
            pos_x: cx * COORD_SCALE,
            pos_y: cy * COORD_SCALE,
            hp: 100 * 256,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        }
    }

    fn ui(spectator: bool) -> UiState {
        UiState::new(0, spectator, Camera { x: 2.0, y: 2.0, zoom: 16.0 })
    }

    fn view_p<'a>(
        map: &'a MapData,
        rules: &'a Ruleset,
        ents: &'a [EntityView],
        pending: &'a [ItemId],
    ) -> View<'a> {
        View {
            entities: ents,
            map,
            ore: &map.ore,
            pending,
            rules,
            screen: (1280.0, 720.0),
            disp: None,
        }
    }

    fn view<'a>(map: &'a MapData, rules: &'a Ruleset, ents: &'a [EntityView]) -> View<'a> {
        View {
            entities: ents,
            map,
            ore: &map.ore,
            pending: &[],
            rules,
            screen: (1280.0, 720.0),
            disp: None,
        }
    }

    /// 设置游戏速度：玩家发一条 `SetSpeed`（seq 递增）；旁观只读不发。
    #[test]
    fn test_set_speed_command_and_spectator_readonly() {
        let mut u = ui(false);
        let out = u.set_speed(2000);
        assert_eq!(out.len(), 1, "一条速度指令");
        assert_eq!(out[0].seq, 1, "seq 从 1 起");
        assert!(
            matches!(out[0].kind, CommandKind::SetSpeed { permille: 2000 }),
            "载荷 = 千分比"
        );
        assert_eq!(u.speed_permille, 2000, "本地展示值同步");
        let out2 = u.set_speed(1000);
        assert_eq!(out2[0].seq, 2, "seq 严格递增");

        let mut spec = ui(true);
        assert!(spec.set_speed(3000).is_empty(), "旁观（只读）不发指令");
    }

    /// 回归：等轴下框选必须在**屏幕空间**求交。
    /// 旧实现只把拖拽矩形的两个对角点反投影成世界矩形——2:1 等轴下这会退化成
    /// 一条细对角带，框里绝大多数单位都选不中（「框选框不住」的真因）。
    #[test]
    fn test_drag_select_covers_spread_units_in_iso() {
        let (m, r) = (map(), rules());
        // 三支己方部队散布在 map 三处（footprint 2×2），外加一支敌方。
        let ents = vec![
            ent(1, 0, 1, 1, 1),
            ent(2, 0, 1, 4, 1),
            ent(3, 0, 1, 1, 4),
            ent(9, 1, 1, 4, 4),
        ];
        let mut u = ui(false);
        u.camera.zoom = 64.0; // 放大到 1 格 ≈ 32px 半宽，三支部队在屏幕上真正散开
        let v = view(&m, &r, &ents);

        // 一个框覆盖前两支、但够不到第三支（屏幕 620..820 × 330..470）。
        let _ = u.on_event(Ev::Down { x: 620.0, y: 330.0, right: false }, &v);
        let _ = u.on_event(Ev::Move(820.0, 470.0), &v);
        let out = u.on_event(Ev::Up { x: 820.0, y: 470.0, right: false }, &v);
        assert!(out.is_empty(), "框选不发指令");
        assert_eq!(u.selection, vec![1, 2], "框内两支己方部队都要选中（旧实现在此为空）");

        // 整个视口都框上 → 三支己方全中，敌方 9 永不入选。
        let _ = u.on_event(Ev::Down { x: 10.0, y: 10.0, right: false }, &v);
        let _ = u.on_event(Ev::Move(1270.0, 710.0), &v);
        let _ = u.on_event(Ev::Up { x: 1270.0, y: 710.0, right: false }, &v);
        assert_eq!(u.selection, vec![1, 2, 3], "全屏框选 = 己方全部、不含敌方");
    }

    /// 屏幕 → 格换算：中心 = 相机格坐标，负坐标 floor 语义。
    #[test]
    fn test_screen_to_grid() {
        let cam = Camera { x: 32.5, y: -1.25, zoom: 16.0 };
        let s = (1280.0, 720.0);
        assert_eq!(screen_to_grid(&cam, s, 640.0, 360.0), GridPos { x: 32, y: -2 });
        let (wx, wy) = cam.screen_to_world(s, 640.0, 360.0);
        assert!((wx - 32.5).abs() < 1e-4 && (wy + 1.25).abs() < 1e-4);
        // 往返一致。
        let (px, py) = cam.world_to_screen(s, wx, wy);
        assert!((px - 640.0).abs() < 1e-3 && (py - 360.0).abs() < 1e-3);
    }

    /// 放置预览：越界/不可走/被占 = 非法；空可建格 = 合法。
    #[test]
    fn test_placement_preview() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(7, 0, 2, 2, 2)];
        // (0,0) 不可走 → 非法。
        assert!(!placement_ok(&m, &r, &ents, 0, 2, &GridPos { x: 0, y: 0 }));
        // 越界（2×2 伸出 6×6 边）→ 非法。
        assert!(!placement_ok(&m, &r, &ents, 0, 2, &GridPos { x: 5, y: 5 }));
        // 与实体占地（(2,2)-(3,3)）重叠 → 非法。
        assert!(!placement_ok(&m, &r, &ents, 0, 2, &GridPos { x: 1, y: 1 }));
        // 空可建 2×2（(4,4)-(5,5)）且在己方建筑 8 格内 → 合法。
        assert!(placement_ok(&m, &r, &ents, 0, 2, &GridPos { x: 4, y: 4 }));
    }

    /// 放置预览与引擎同口径：必须靠近**己方**建筑；敌建筑不扩范围。
    #[test]
    fn test_placement_preview_requires_nearby_own_building() {
        let r = rules();
        let m = MapData {
            w: 48,
            h: 48,
            walk: vec![1; 48 * 48],
            build: vec![1; 48 * 48],
            ore: vec![0; 48 * 48],
            ore_regen_per_tick: 0,
            initial: Vec::new(),
        };
        let ents = vec![ent(7, 0, 2, 2, 2)];
        assert!(
            placement_ok(&m, &r, &ents, 0, 2, &GridPos { x: 4, y: 4 }),
            "己方建筑 8 格内应显示绿框"
        );
        assert!(
            !placement_ok(&m, &r, &ents, 0, 2, &GridPos { x: 40, y: 40 }),
            "超出建造范围应显示红框"
        );
        assert!(
            !placement_ok(&m, &r, &ents, 1, 2, &GridPos { x: 4, y: 4 }),
            "敌建筑不能扩己方建造范围"
        );
    }

    /// 框选 → 右键敌方 = Attack（带选择集 + seq 递增）；点空地 = Move（格坐标）。
    #[test]
    fn test_select_and_move_attack() {
        let (m, r) = (map(), rules());
        let ents = vec![
            ent(1, 0, 1, 1, 1),
            ent(2, 0, 1, 1, 2),
            ent(9, 1, 1, 3, 3),
        ];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        // 拖拽框选己方两个 2×2。
        let _ = u.on_event(Ev::Down { x: 500.0, y: 200.0, right: false }, &v);
        let _ = u.on_event(Ev::Move(700.0, 480.0), &v);
        let out = u.on_event(Ev::Up { x: 700.0, y: 480.0, right: false }, &v);
        assert!(out.is_empty(), "框选不发指令");
        assert_eq!(u.selection, vec![1, 2]);

        // 左键点敌方实体（世界格 (3.5,3.5)）→ 单击 = 下令 Attack。
        let (px, py) = u.camera.world_to_screen(v.screen, 3.5, 3.5);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let out = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(out.len(), 1, "左键点敌方 = 一条 Attack");
        let c = &out[0];
        assert_eq!((c.player, c.seq, c.tick), (0, 1, 0));
        assert!(matches!(
            &c.kind,
            CommandKind::Attack { units, target } if units == &vec![1, 2] && *target == 9
        ));

        // 左键点空地 → 多单位**散开**：每人一条 Move、目标格互不相同。
        let (px, py) = u.camera.world_to_screen(v.screen, 3.2, 1.2);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let out = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(out.len(), 2, "两个单位各得一条 Move（散开）");
        let mut targets: Vec<GridPos> = Vec::new();
        for (i, cmd) in out.iter().enumerate() {
            assert_eq!(cmd.seq, 2 + i as u64, "seq 严格递增");
            match &cmd.kind {
                CommandKind::Move { units, to } => {
                    assert_eq!(units.len(), 1, "每条指令只带一个单位");
                    targets.push(to.clone());
                }
                other => panic!("期望 Move，得到 {other:?}"),
            }
        }
        assert_ne!(targets[0], targets[1], "两个目标格必须不同（不叠在一起）");

        // 右键「点一下」（按下即抬起、无拖动）= 取消选中（不再下移动令）。
        let out = u.on_event(Ev::Down { x: 640.0, y: 360.0, right: true }, &v);
        assert!(out.is_empty(), "右键按下不下令");
        assert_eq!(u.selection, vec![1, 2], "按下右键**不**立即取消（要等抬起判定）");
        let out = u.on_event(Ev::Up { x: 641.0, y: 361.0, right: true }, &v);
        assert!(out.is_empty(), "右键抬起不下令");
        assert!(u.selection.is_empty(), "未拖动 = 点一下 → 清除选中");
    }

    /// 右键拖动 = 平移地图（RA2 手感）：拖动过程中相机移动、抬起**不**取消选中。
    #[test]
    fn test_right_drag_pans_camera_without_clearing_selection() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1)];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        u.selection = vec![1];
        let (cx0, cy0) = (u.camera.x, u.camera.y);

        let _ = u.on_event(Ev::Down { x: 600.0, y: 300.0, right: true }, &v);
        assert_eq!(u.selection, vec![1], "按下右键不清选中");
        // 第一次移动（还没过阈值）→ 不过早判定为拖动。
        let _ = u.on_event(Ev::Move(602.0, 301.0), &v);
        assert!(!u.right_dragging, "2px 移动仍在点击容差内");
        // 越过阈值 → 拖动生效，相机随鼠标反向平移（地图跟手）。
        let _ = u.on_event(Ev::Move(700.0, 320.0), &v);
        assert!(u.right_dragging, "越过阈值 = 拖动");
        assert!(
            (u.camera.x - cx0).abs() + (u.camera.y - cy0).abs() > 0.5,
            "拖动必须移动相机"
        );
        let out = u.on_event(Ev::Up { x: 700.0, y: 320.0, right: true }, &v);
        assert!(out.is_empty(), "拖动抬起不下令");
        assert_eq!(u.selection, vec![1], "拖动抬起不取消选中");
    }

    /// 选中矿车 + 左键点**有矿的格** → `Mine { target }`（指定矿区）；
    /// 点没矿的格仍走 `Move`；混合选择时矿车采矿、其它单位照常移动。
    #[test]
    fn test_click_ore_with_miner_sends_mine_order() {
        let r = rules();
        // 6×6 夹具，只把 (2,2) 置成有矿。
        let mut m = map();
        m.ore[2 * 6 + 2] = 100;
        let ents = vec![ent(1, 0, 5, 0, 0)];
        let v = view(&m, &r, &ents);
        let mut u = ui(false);
        u.selection = vec![1];
        let (px, py) = u.camera.world_to_screen(v.screen, 2.5, 2.5);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let out = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(out.len(), 1, "矿车点矿 = 一条 Mine");
        match &out[0].kind {
            CommandKind::Mine { units, target } => {
                assert_eq!(units, &vec![1], "带选择集");
                let t = target.as_ref().expect("指定矿区");
                assert_eq!((t.x, t.y), (2, 2), "目标 = 点击的矿格");
            }
            other => panic!("期望 Mine，得到 {other:?}"),
        }
        assert!(u.status.contains("采矿"), "状态栏提示：{}", u.status);

        // 点没有矿的格 → 仍是 Move（不会把矿车派去空地采空气）。
        let v2 = view(&m, &r, &ents);
        let (px, py) = u.camera.world_to_screen(v2.screen, 4.5, 1.5);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v2);
        let out = u.on_event(Ev::Up { x: px, y: py, right: false }, &v2);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0].kind, CommandKind::Move { .. }), "非矿格 = Move");
    }

    /// 混合选择（矿车 + 坦克）点矿格 → 矿车 Mine、坦克 Move（各自一条）。
    #[test]
    fn test_mixed_selection_click_ore_splits_orders() {
        let r = rules();
        let mut m = map();
        m.ore[2 * 6 + 2] = 100;
        let ents = vec![ent(1, 0, 5, 0, 0), ent(2, 0, 1, 1, 0)];
        let v = view(&m, &r, &ents);
        let mut u = ui(false);
        u.selection = vec![1, 2];
        let (px, py) = u.camera.world_to_screen(v.screen, 2.5, 2.5);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let out = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(out.len(), 2, "矿车 Mine + 坦克 Move");
        assert!(
            matches!(&out[0].kind, CommandKind::Mine { units, .. } if units == &vec![1]),
            "第一条 = 矿车 Mine：{:?}",
            out[0].kind
        );
        assert!(
            matches!(&out[1].kind, CommandKind::Move { units, .. } if units == &vec![2]),
            "第二条 = 坦克 Move：{:?}",
            out[1].kind
        );
    }

    /// 放置预览：右键/Esc 取消后不再被 `sync` 自动重开；点「可放置」图标可重新进入。
    #[test]
    fn test_place_cancel_and_reenter_from_icon() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 3, 0, 0)];
        let pending = [2u32]; // item 2 = 建筑（fixtures）
        let v = view_p(&m, &r, &ents, &pending);
        let mut u = ui(false);

        u.sync(1, &ents, &pending, &r);
        assert_eq!(u.placing, Some(2), "完工自动进入预览");

        // 右键点一下（不拖动）→ 取消放置
        let _ = u.on_event(Ev::Down { x: 600.0, y: 300.0, right: true }, &v);
        let _ = u.on_event(Ev::Up { x: 601.0, y: 301.0, right: true }, &v);
        assert_eq!(u.placing, None, "右键取消放置");

        u.sync(2, &ents, &pending, &r);
        assert_eq!(u.placing, None, "取消后 sync 不得自动重开（否则取消立刻被撤销）");

        // 点「可放置」图标 → 重新进入预览（绿色方格）
        let out = u.pick_item(&v, 2);
        assert!(out.is_empty(), "重新进入预览不发指令");
        assert_eq!(u.placing, Some(2), "点图标恢复放置模式");

        // Esc 取消同理，并且记账后 sync 仍不重开。
        let _ = u.on_event(Ev::Esc, &v);
        assert_eq!(u.placing, None, "Esc 取消放置");
        u.sync(3, &ents, &pending, &r);
        assert_eq!(u.placing, None, "Esc 取消后也不自动重开");
    }

    /// Esc 语义：先取消（放置 → 菜单 → 选中），**没东西可取消时打开设置面板**
    /// （里面有「退出游戏」）——这是窗口化下的退出入口。
    #[test]
    fn test_escape_cancels_then_opens_settings() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1)];
        let v = view(&m, &r, &ents);
        let mut u = ui(false);
        u.selection = vec![1];
        let _ = u.on_event(Ev::Esc, &v);
        assert!(u.selection.is_empty(), "第一次 Esc = 清选中");
        assert!(!u.settings_open, "还有东西可取消时不弹面板");
        let _ = u.on_event(Ev::Esc, &v);
        assert!(u.settings_open, "无对象可取消 → Esc 打开设置面板（退出入口）");
    }

    /// 拖拽态兜底：`abort_right_drag` 后鼠标移动不再平移；设置面板打开时也不起拖。
    #[test]
    fn test_right_drag_abort_and_modal_guard() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1)];
        let v = view(&m, &r, &ents);
        let mut u = ui(false);
        let _ = u.on_event(Ev::Down { x: 600.0, y: 300.0, right: true }, &v);
        let _ = u.on_event(Ev::Move(700.0, 320.0), &v);
        assert!(u.right_dragging, "拖动中");
        u.abort_right_drag();
        let cam = (u.camera.x, u.camera.y);
        let _ = u.on_event(Ev::Move(900.0, 500.0), &v);
        assert_eq!((u.camera.x, u.camera.y), cam, "清拖拽后鼠标移动不再平移地图");

        u.settings_open = true;
        let _ = u.on_event(Ev::Down { x: 400.0, y: 300.0, right: true }, &v);
        assert!(u.right_drag_from.is_none(), "设置面板（模态）里不起拖拽");
    }

    /// 相机平移**吸附整像素**：任何相机位置下，格点（含半格）都落在整像素上
    /// （地面/地物/单位所有图层同步整像素步进，避免亚像素相对运动造成的“涨缩”错觉）。
    #[test]
    fn test_camera_projection_snaps_to_whole_pixels() {
        for (dx, dy) in [(0.0f32, 0.0f32), (0.13, 0.0), (0.37, 0.61), (-1.7, 2.3)] {
            let c = Camera { x: 10.0 + dx, y: 10.0 + dy, zoom: 48.0 };
            for (gx, gy) in [(12.0f32, 11.0f32), (12.5, 11.5), (0.0, 0.0)] {
                let (px, py) = c.world_to_screen((1280.0, 720.0), gx, gy);
                assert!((px - px.round()).abs() < 1e-3, "x 应为整像素：{px}");
                assert!((py - py.round()).abs() < 1e-3, "y 应为整像素：{py}");
            }
        }
        // 亚像素微移（不跨像素）→ 投影完全一致
        let mut c = Camera { x: 10.0, y: 10.0, zoom: 48.0 };
        let p1 = c.world_to_screen((1280.0, 720.0), 12.0, 11.0);
        c.x += 0.1;
        c.y += 0.1;
        let p2 = c.world_to_screen((1280.0, 720.0), 12.0, 11.0);
        assert_eq!(p1.0, p2.0, "x 方向同像素内微移不应改变投影");
    }

    /// 相机平移符号约定：`pan_screen(+dx)` = 相机向右 → 画面内容左移。
    /// （方向键/边缘滚屏都靠这条约定，写死防回退。）
    #[test]
    fn test_pan_screen_sign_convention() {
        let mut c = Camera { x: 5.0, y: 5.0, zoom: 64.0 };
        let before = c.world_to_screen((1280.0, 720.0), 5.0, 5.0);
        c.pan_screen(100.0, 0.0);
        let after = c.world_to_screen((1280.0, 720.0), 5.0, 5.0);
        assert!(after.0 < before.0, "相机右移 → 屏幕内容左移");
        let mut d = Camera { x: 5.0, y: 5.0, zoom: 64.0 };
        let b2 = d.world_to_screen((1280.0, 720.0), 5.0, 5.0);
        d.pan_screen(0.0, 100.0);
        let a2 = d.world_to_screen((1280.0, 720.0), 5.0, 5.0);
        assert!(a2.1 < b2.1, "相机下移 → 屏幕内容上移");
    }

    /// 屏幕边缘滚屏方向：四边 + 中心（纯函数，渲染层据此平移相机）。
    #[test]
    fn test_edge_scroll_directions() {
        let screen = (1280.0, 720.0);
        assert_eq!(edge_scroll(2.0, 360.0, screen), (-1.0, 0.0), "左缘 → 相机向左");
        assert_eq!(edge_scroll(1279.0, 360.0, screen), (1.0, 0.0), "右缘 → 相机向右");
        assert_eq!(edge_scroll(640.0, 1.0, screen), (0.0, -1.0), "上缘 → 相机向上");
        assert_eq!(edge_scroll(640.0, 719.0, screen), (0.0, 1.0), "下缘 → 相机向下");
        assert_eq!(edge_scroll(640.0, 360.0, screen), (0.0, 0.0), "中心不滚");
        assert_eq!(edge_scroll(8.0, 8.0, screen), (-1.0, -1.0), "左上角 = 双轴");
    }

    /// D = 部署选中 MCV（单实体 Deploy）；B 菜单点条目 = Build/Train；F10 = Resign；
    /// 非法放置拒绝（不发指令）、合法放置发 Place。
    #[test]
    fn test_deploy_build_place_resign() {
        let (m, r) = (map(), rules());
        // 己方建造厂（item 2，2×2）在 (0,2)：放置预览需要己方建筑在建造范围内。
        let ents = vec![ent(5, 0, 1, 1, 1), ent(6, 0, 2, 0, 2)];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        u.selection = vec![5];
        let out = u.on_event(Ev::Key('d'), &v);
        assert!(matches!(&out[0].kind, CommandKind::Deploy { unit } if *unit == 5));

        // B 开菜单，点第 2 行（item 2 建筑）→ Build + 放置模式。
        let _ = u.on_event(Ev::Key('b'), &v);
        assert!(u.menu_open);
        let rows = menu_rows(&r);
        let (_, rect) = rows[1];
        let out = u.on_event(
            Ev::Down { x: rect.0 + 4.0, y: rect.1 + 4.0, right: false },
            &v,
        );
        assert!(matches!(&out[0].kind, CommandKind::Build { item } if *item == 2));
        // 新流程：点建筑只下令，**不立刻进放置模式**（放置由权威 pending 驱动）。
        assert_eq!(u.placing, None, "未完工前不进入放置模式");
        assert_eq!(u.queue.len(), 1, "条目入账（本地侧账，渲染不再依赖）");

        // 权威观察报告「完工待放置」→ 自动进入预览（RA2 行为）。
        u.sync(50, &ents, &[2], &r);
        assert_eq!(u.placing, Some(2), "完工后自动进入放置模式");

        // 合法格发 Place → 发送后仍保留预览（等 pending 收敛，被拒可重试）。
        let (px, py) = u.camera.world_to_screen(v.screen, 4.5, 4.5);
        let out = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        assert!(matches!(&out[0].kind, CommandKind::Place { .. }));
        assert_eq!(u.placing, Some(2), "发 Place 后保留预览直到 pending 收敛");

        // 再点 = 重试 Place（引擎静默拒后可恢复）。
        let out = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        assert!(matches!(&out[0].kind, CommandKind::Place { .. }), "可重发 Place");

        // 引擎接受 → pending 清空 + 实体出现 → 退出放置模式。
        let mut ents2 = ents.clone();
        ents2.push(ent(9, 0, 2, 4, 4));
        u.sync(60, &ents2, &[], &r);
        assert_eq!(u.placing, None, "pending 清空后退出放置模式");
    }

    /// 仅悬停移动（无按键）→ `ui.cursor` 逐帧更新、放置预览格随之变。
    #[test]
    fn test_hover_move_tracks_cursor_and_preview_cell() {
        let (m, r) = (map(), rules());
        let ents: Vec<EntityView> = Vec::new();
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        u.placing = Some(2);
        assert!(u.on_event(Ev::Move(640.0, 360.0), &v).is_empty(), "悬停不发指令");
        assert_eq!(u.cursor, (640.0, 360.0));
        assert_eq!(
            screen_to_grid(&u.camera, v.screen, u.cursor.0, u.cursor.1),
            GridPos { x: 2, y: 2 },
            "预览格跟随指针（屏幕中心 = 相机格）"
        );
        let _ = u.on_event(Ev::Move(700.0, 360.0), &v);
        // 等轴：屏幕 +60px 在 zoom=16 时 = +3.75 格沿 (+x,-y) 对角线
        // → floor 后 (5, -2)。这条断言锁的是「等轴反投影」而非线性换算。
        assert_eq!(
            screen_to_grid(&u.camera, v.screen, u.cursor.0, u.cursor.1),
            GridPos { x: 5, y: -2 },
            "预览格逐帧跟随（等轴反投影，同一换算）"
        );
    }

    /// 旁观席位只读：任何输入事件都不产出指令（双保险其一）。
    #[test]
    fn test_spectator_never_emits_commands() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(5, 0, 1, 1, 1)];
        let mut u = ui(true);
        let v = view(&m, &r, &ents);
        u.selection = vec![5];
        for ev in [
            Ev::Key('d'),
            Ev::Key('b'),
            Ev::ResignKey,
            Ev::Down { x: 640.0, y: 360.0, right: true },
            Ev::Down { x: 640.0, y: 360.0, right: false },
            Ev::Up { x: 640.0, y: 360.0, right: false },
            Ev::CtrlNum(1),
            Ev::Num(1),
        ] {
            assert!(u.on_event(ev, &v).is_empty(), "旁观不得发指令: {ev:?}");
        }
    }

    /// 编队：Ctrl+N 记选择集、N 恢复（只保留仍存在且归属己方的实体）。
    #[test]
    fn test_control_groups() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1), ent(2, 0, 1, 1, 2)];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        u.selection = vec![1, 2, 99];
        let _ = u.on_event(Ev::CtrlNum(3), &v);
        u.selection.clear();
        let _ = u.on_event(Ev::Num(3), &v);
        assert_eq!(u.selection, vec![1, 2], "失效 id 过滤");
    }

    /// S = 停止：选中单位发一条 Stop；旁观/空选中/设置面板不发。
    #[test]
    fn test_stop_key_sends_stop_for_selection() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1), ent(2, 0, 1, 1, 2), ent(9, 1, 1, 3, 3)];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        u.selection = vec![1, 2];
        let out = u.on_event(Ev::Key('s'), &v);
        assert_eq!(out.len(), 1, "S 发一条 Stop");
        assert_eq!(out[0].seq, 1, "seq 从 1 起");
        assert!(matches!(&out[0].kind, CommandKind::Stop { units } if units == &vec![1, 2]));

        // 空选中不发。
        u.selection.clear();
        assert!(u.on_event(Ev::Key('s'), &v).is_empty(), "空选中不发 Stop");

        // 设置面板打开时不发。
        u.selection = vec![1];
        u.settings_open = true;
        assert!(u.on_event(Ev::Key('s'), &v).is_empty(), "设置面板打开时不发 Stop");
        u.settings_open = false;

        // 旁观只读不发。
        let mut spec = ui(true);
        spec.selection = vec![1];
        assert!(spec.on_event(Ev::Key('s'), &v).is_empty(), "旁观不发 Stop");
    }

    /// Ctrl+A = 全选己方作战单位（带武器），不含矿车/建筑/敌方。
    #[test]
    fn test_ctrl_a_selects_all_combat_units() {
        let (m, r) = (map(), armed_rules());
        let ents = vec![
            ent(1, 0, 1, 1, 1), // 载具（有武器）
            ent(2, 0, 3, 1, 2), // 步兵（有武器）
            ent(3, 0, 5, 2, 2), // 矿车（无武器）
            ent(4, 0, 2, 3, 3), // 建筑（无武器）
            ent(9, 1, 1, 4, 4), // 敌方
        ];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        let out = u.on_event(Ev::CtrlA, &v);
        assert!(out.is_empty(), "全选不发指令");
        assert_eq!(u.selection, vec![1, 2], "只选己方带武器的作战单位");

        // 旁观只读不选。
        let mut spec = ui(true);
        let _ = spec.on_event(Ev::CtrlA, &v);
        assert!(spec.selection.is_empty(), "旁观不选");

        // 设置面板打开时不选。
        u.settings_open = true;
        u.selection.clear();
        let _ = u.on_event(Ev::CtrlA, &v);
        assert!(u.selection.is_empty(), "设置面板打开时不选");
    }

    /// 双击同类：选中屏幕内全部同类；双击生产建筑仍设主生产建筑。
    #[test]
    fn test_double_click_same_kind_and_primary_producer() {
        let (m, r) = (map(), rules());
        let ents = vec![
            ent(1, 0, 1, 1, 1),
            ent(2, 0, 1, 2, 1),
            ent(3, 0, 3, 1, 3),
            ent(9, 1, 1, 4, 4),
        ];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        let (px, py) = u.camera.world_to_screen(v.screen, 1.5, 1.5);
        // 第一下：选中单个。
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let _ = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(u.selection, vec![1]);
        // 第二下：双击 → 屏幕内同类（1、2），不含步兵 3 / 敌方 9。
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let _ = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(u.selection, vec![1, 2], "双击同类选中屏幕内全部同类");

        // 双击生产建筑 → 仍设主生产建筑（不发同类多选）。
        let (m2, r2) = (map(), barracks_rules());
        let ents2 = vec![ent(4, 0, 2, 3, 3)];
        let v2 = view(&m2, &r2, &ents2);
        let mut u2 = ui(false);
        let (bx, by) = u2.camera.world_to_screen(v2.screen, 3.5, 3.5);
        let _ = u2.on_event(Ev::Down { x: bx, y: by, right: false }, &v2);
        let _ = u2.on_event(Ev::Up { x: bx, y: by, right: false }, &v2);
        assert_eq!(u2.selection, vec![4], "第一下选中兵营");
        let _ = u2.on_event(Ev::Down { x: bx, y: by, right: false }, &v2);
        let out = u2.on_event(Ev::Up { x: bx, y: by, right: false }, &v2);
        assert_eq!(out.len(), 1, "双击兵营发一条 SetPrimaryProducer");
        assert!(matches!(
            &out[0].kind,
            CommandKind::SetPrimaryProducer { building } if *building == 4
        ));
    }


    // ---- P4 C1：HUD 不穿透 / 旧小地图热区删除 ----

    #[test]
    fn test_click_on_old_minimap_area_does_not_move_camera() {
        let (m, r) = (map(), rules());
        let ents: Vec<EntityView> = Vec::new();
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        let (cx, cy) = (u.camera.x, u.camera.y);
        let (sw, sh) = v.screen;
        let (x, y) = (sw - 102.0, sh - 102.0); // 旧 minimap_rect 中心
        let _ = u.on_event(Ev::Down { x, y, right: false }, &v);
        let _ = u.on_event(Ev::Up { x, y, right: false }, &v);
        assert_eq!((u.camera.x, u.camera.y), (cx, cy), "旧小地图热区不得再移动相机");
    }

    #[test]
    fn test_hud_consumed_click_sends_no_command() {
        use crate::ui::{hud_hit, HudLayout};
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1)];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        u.selection = vec![1];
        let screen = v.screen;
        let layout = HudLayout::default();
        let pos = (screen.0 - 100.0, 600.0); // 侧栏空白处
        assert!(hud_hit(screen, pos, &layout));
        let raw = vec![
            Ev::Down { x: pos.0, y: pos.1, right: false },
            Ev::Up { x: pos.0, y: pos.1, right: false },
        ];
        let mut out = Vec::new();
        for ev in filter_world_events(raw, true) {
            out.extend(u.on_event(ev, &v));
        }
        assert!(out.is_empty(), "HUD 点击不得产生 Move 指令");
        assert_eq!(u.selection, vec![1], "选择集不被清空");
    }

    // ---- P4 C2：选择集 / 框选 / 拾取 ----

    #[test]
    fn test_selection_drops_dead_entities_on_sync() {
        let (m, r) = (map(), rules());
        let alive = vec![ent(1, 0, 1, 1, 1), ent(3, 0, 1, 1, 3)];
        let ent2 = ent(2, 0, 1, 1, 2);
        let mut u = ui(false);
        u.selection = vec![1, 2, 3];
        u.groups[1] = vec![2, 3];
        let _ = &m;
        let _ = ent2;
        u.sync(1, &alive, &[], &r);
        assert_eq!(u.selection, vec![1, 3]);
        assert_eq!(u.groups[1], vec![3]);
    }

    #[test]
    fn test_selection_drops_entities_that_changed_owner() {
        let (_m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1), ent(2, 1, 1, 1, 2)];
        let mut u = ui(false);
        u.selection = vec![1, 2];
        u.groups[2] = vec![1, 2];
        u.sync(1, &ents, &[], &r);
        assert_eq!(u.selection, vec![1]);
        assert_eq!(u.groups[2], vec![1]);
    }

    #[test]
    fn test_box_select_prefers_units_over_buildings() {
        let (m, r) = (map(), rules());
        let ents = vec![
            ent(1, 0, 3, 1, 1),
            ent(2, 0, 3, 1, 2),
            ent(3, 0, 2, 3, 1),
        ];
        let u = ui(false);
        let v = view(&m, &r, &ents);
        let ids = select_screen_rect(
            &u.camera,
            v.screen,
            &r,
            &ents,
            0,
            (0.0, 0.0, v.screen.0, v.screen.1),
            v.disp,
        );
        assert_eq!(ids, vec![1, 2], "混编框选只选单位");
    }

    #[test]
    fn test_box_select_buildings_only_keeps_buildings() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(3, 0, 2, 2, 2)];
        let u = ui(false);
        let v = view(&m, &r, &ents);
        let ids = select_screen_rect(
            &u.camera,
            v.screen,
            &r,
            &ents,
            0,
            (0.0, 0.0, v.screen.0, v.screen.1),
            v.disp,
        );
        assert_eq!(ids, vec![3], "只框到建筑时保留建筑");
    }

    #[test]
    fn test_click_with_empty_selection_sends_nothing() {
        let (m, r) = (map(), rules());
        let ents = vec![ent(1, 0, 1, 1, 1)];
        let mut u = ui(false);
        let v = view(&m, &r, &ents);
        let (px, py) = u.camera.world_to_screen(v.screen, 4.5, 4.5);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let out = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert!(out.is_empty(), "空选择左键点地不发指令");
    }

    #[test]
    fn test_pick_uses_display_position() {
        let (m, mut r) = (map(), rules());
        // 用 1×1 单位，便于区分权威格 [3,4) 与显示格 [2.5,3.5)。
        r.items.get_mut(&3).unwrap().footprint = (1, 1);
        let ents = vec![ent(1, 0, 3, 3, 3)];
        let mut disp = BTreeMap::new();
        disp.insert(1u64, (2.5, 3.0));
        let mut u = ui(false);
        let mut v = view(&m, &r, &ents);
        v.disp = Some(&disp);

        let (px, py) = u.camera.world_to_screen(v.screen, 2.75, 3.25);
        let _ = u.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let _ = u.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert_eq!(u.selection, vec![1], "点击显示位置应选中实体");

        // 只落在权威位置、不在显示位置的点不应选中（旧实现在此会选中）。
        let (px, py) = u.camera.world_to_screen(v.screen, 3.75, 3.25);
        let mut u2 = ui(false);
        let _ = u2.on_event(Ev::Down { x: px, y: py, right: false }, &v);
        let _ = u2.on_event(Ev::Up { x: px, y: py, right: false }, &v);
        assert!(u2.selection.is_empty(), "权威位置旧点不再命中（拾取跟随显示坐标）");
    }

    // ---- P4 C5：边缘滚屏通用规则 ----

    #[test]
    fn test_edge_scroll_allowed_when_recent_move() {
        assert!(edge_scroll_allowed(10.0, 10.5, true));
    }

    #[test]
    fn test_edge_scroll_stops_after_idle() {
        assert!(!edge_scroll_allowed(10.0, 12.0, true));
    }

    #[test]
    fn test_edge_scroll_not_at_edge() {
        assert!(edge_scroll_allowed(0.0, 100.0, false));
    }

    // ---- P4 C7：客户端放置预览与引擎共用 placement_check ----

    #[test]
    fn test_placement_preview_matches_engine() {
        use engine::{Fixed, MapState, MoveIntegrator, PlayerState, RngState, WorldState};
        let r = rules();
        let mut map = MapData {
            w: 24,
            h: 24,
            walk: vec![1u8; 24 * 24],
            build: vec![1u8; 24 * 24],
            ore: vec![0u32; 24 * 24],
            ore_regen_per_tick: 0,
            initial: Vec::new(),
        };
        for x in 0..24i64 {
            map.walk[(10 * 24 + x) as usize] = if x % 3 == 0 { 0 } else { 1 };
            map.build[(12 * 24 + x) as usize] = if x % 4 == 0 { 0 } else { 1 };
        }
        for k in 0..40i64 {
            let x = (k * 7 + 3) % 24;
            let y = (k * 11 + 5) % 24;
            map.ore[(y * 24 + x) as usize] = 2000;
        }
        let raw = [(1u64, 0u8, 2u32, 4i64, 4i64), (2, 0, 1, 8, 8), (3, 1, 2, 14, 14), (4, 1, 3, 2, 2)];
        let mut entities = BTreeMap::new();
        let mut views = Vec::new();
        for (id, owner, kind, gx, gy) in raw {
            entities.insert(
                id,
                engine::Entity {
                    id,
                    owner,
                    kind,
                    pos_x: Fixed(gx * COORD_SCALE),
                    pos_y: Fixed(gy * COORD_SCALE),
                    hp: 10_000,
                    move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
                    order: None,
                    move_target: None,
                    attack_target: None,
                    attack_cooldown: 0,
                    auto_attack: false,
                    repairing: false,
                    deploy: None,
                    miner: None,
                },
            );
            views.push(ent(id, owner, kind, gx, gy));
        }
        let mut players = BTreeMap::new();
        players.insert(0u8, PlayerState { funds: 1000 });
        players.insert(1u8, PlayerState { funds: 1000 });
        let w = WorldState {
            tick: 0,
            rng: RngState(0),
            players,
            queues: BTreeMap::new(),
            entities,
            map: MapState::new(24, 24, map.walk.iter().map(|&v| v.max(1)).collect(), BTreeMap::new()),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: 5,
        };
        let ore = |x: i32, y: i32| -> u32 {
            if x < 0 || y < 0 || x >= 24 || y >= 24 {
                0
            } else {
                map.ore[y as usize * 24 + x as usize]
            }
        };
        let (mut yes, mut no) = (0, 0);
        for y in 0..20 {
            for x in 0..20 {
                let at = GridPos { x, y };
                let occupants = w.entities.values().map(|e| {
                    (
                        e.owner,
                        e.kind,
                        GridPos {
                            x: e.pos_x.0.div_euclid(COORD_SCALE) as i32,
                            y: e.pos_y.0.div_euclid(COORD_SCALE) as i32,
                        },
                    )
                });
                let engine_ok =
                    engine::placement_check(&map, &r, occupants, &ore, 0, 2, at).is_ok();
                let client_ok = placement_ok(&map, &r, &views, 0, 2, &at);
                assert_eq!(client_ok, engine_ok, "格 ({x},{y}) 预览必须与引擎一致");
                if client_ok {
                    yes += 1;
                } else {
                    no += 1;
                }
            }
        }
        assert!(yes > 0 && no > 0, "用例需同时覆盖可放与不可放（yes={yes}, no={no}）");
    }

    #[test]
    fn test_resign_cmd_spectator_none_and_player_increments_seq() {
        let mut spec = UiState::new(1, true, Camera { x: 0.0, y: 0.0, zoom: 48.0 });
        assert!(spec.resign_cmd().is_none(), "旁观不产生投降指令");
        let mut me = UiState::new(1, false, Camera { x: 0.0, y: 0.0, zoom: 48.0 });
        let a = me.resign_cmd().expect("player resign");
        assert_eq!(a.player, 1);
        assert_eq!(a.seq, 1);
        assert!(matches!(a.kind, CommandKind::Resign));
        let b = me.resign_cmd().expect("second resign");
        assert_eq!(b.seq, 2);
    }
}

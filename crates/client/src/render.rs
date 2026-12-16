//! 渲染层（macroquad）：顶视素颜——实体色块（己方/敌方/中立分色）、血条、
//! 选中框、放置预览（非法格红框）、生产队列条目、小地图（右下，实体点 +
//! 视口框）、资金/电力读数、终局横幅（`EndState`：胜负/平 + reason）。
//!
//! # 语义契约
//!
//! - **零模拟逻辑**：画面只消费 [`protocol::Observation`] 回包 + 本地静态
//!   数据表（地图/规则表——协议不下发地图）；放置红/绿框是渲染层提示
//!   （[`crate::input::placement_ok`]），权威判定在引擎 `Place` 应用阶段。
//!   生产队列面板读观察的**己方权威字段**（`production` / `pending_placement`，
//!   Task 22 协议补全），不再是本地命令侧账。
//! - 小地图由 [`protocol::Observation::entities`] **本地绘制**（协议无聚合
//!   数据——客户端自己画）：实体点 + 当前视口框 + 点击跳转（输入层处理）。
//! - 窗内文字一律 ASCII（macroquad 内置字体无 CJK 字形；中文文档见 README）。

use macroquad::material::{gl_use_default_material, gl_use_material};
use macroquad::models::{draw_mesh, Mesh, Vertex};
use macroquad::prelude::*;

use engine::ruleset::{ItemCategory, Ruleset};
use engine::{EndState, MapData, Outcome, TeamAssignment, Verdict};
use protocol::{EntityView, Observation, PlayerId, PlayerResultView, ReasonView, VerdictView};

use crate::art;
use crate::l10n;
use crate::terrain;
use crate::input::{menu_rows, placement_ok_with_ore, screen_to_grid, UiState};

/// 一帧画面所需的全部只读数据。
pub struct Scene<'a> {
    /// 最新观察（`None` = 尚未收到帧）。
    pub obs: Option<&'a Observation>,
    /// 本地静态地图。
    pub map: &'a MapData,
    /// **当前矿脉剩余储量**（行主序，长度 = w×h；来源 = 观察面 `Observation::ore`，
    /// 采空即 0）。用它画矿，而不是静态 `map.ore`——否则采完矿地图看不出来。
    pub ore: &'a [u32],
    /// 实体的**显示坐标**（格，浮点）：对权威位置做指数平滑，消除 20Hz 采样的
    /// 「格子感」/瞬移。只影响渲染，不影响权威状态与命中判定。
    pub disp: &'a std::collections::BTreeMap<u64, (f32, f32)>,
    /// 本地静态规则表。
    pub rules: &'a Ruleset,
    /// 输入层状态（相机/选择/放置/生产单）。
    pub ui: &'a UiState,
    /// 终局裁决（引擎回包；`None` = 未终局）。
    pub end: Option<&'a EndState>,
    /// 队伍映射（比赛配置；用于把胜队显示成 TEAM n）。
    pub teams: &'a TeamAssignment,
    /// 连接已关闭（TCP 对端收尾）。
    pub closed: bool,
    /// 单位朝向（渲染用，从位移推导；不进权威状态）。
    pub facings: &'a crate::input::Facings,
    /// 炮塔朝向（渲染用，来自观察面的「有目标时」字段；不进权威状态）。
    pub turrets: &'a crate::input::Turrets,
    /// 开火特效队列（枪口焰/曳光弹/命中火花）。
    pub shots: &'a [crate::obs_cache::ShotFx],
    /// 离线烘焙精灵（`None` = 资产缺失，全部退回程序化几何）。
    pub sprites: Option<&'a crate::sprites::Sprites>,
    /// 语言（中文/英文；由 CJK 字体是否加载决定）。
    pub lang: crate::l10n::Lang,
    /// CJK 字体（无则用内置 ASCII 字体）。
    pub font: Option<&'a Font>,
    /// PF8：地面 16×16 分块网格缓存（按矿量/缩放失效）。
    pub ground: &'a std::cell::RefCell<GroundCache>,
}

fn owner_color(owner: PlayerId, me: PlayerId, spectator: bool) -> Color {
    if spectator {
        // 上帝视角：按席位分色。
        const PALETTE: [Color; 6] = [
            Color::new(0.25, 0.55, 1.00, 1.0),
            Color::new(0.95, 0.30, 0.30, 1.0),
            Color::new(0.30, 0.85, 0.40, 1.0),
            Color::new(0.95, 0.85, 0.25, 1.0),
            Color::new(0.80, 0.40, 0.95, 1.0),
            Color::new(0.30, 0.85, 0.85, 1.0),
        ];
        return PALETTE[owner as usize % PALETTE.len()];
    }
    if owner == me {
        Color::new(0.25, 0.55, 1.00, 1.0) // 己方：蓝
    } else if owner < 8 {
        Color::new(0.95, 0.30, 0.30, 1.0) // 敌方：红
    } else {
        Color::new(0.55, 0.55, 0.55, 1.0) // 中立/未知：灰
    }
}


/// 绘制一帧。
pub fn draw(scene: &Scene) {
    clear_background(Color::new(0.07, 0.08, 0.10, 1.0));
    draw_ground(scene);
    draw_entities(scene);
    draw_shots(scene);
    draw_ghost(scene);
    draw_drag(scene);
    if scene.ui.menu_open && !scene.ui.spectator {
        draw_menu(scene);
    }
    draw_banner(scene);
}

/// 两色线性混合（地形大色块过渡用）。
fn mix(a: u32, b: u32, t: f32) -> Color {
    let (ca, cb) = (art::c(a), art::c(b));
    let t = t.clamp(0.0, 1.0);
    Color::new(
        ca.r + (cb.r - ca.r) * t,
        ca.g + (cb.g - ca.g) * t,
        ca.b + (cb.b - ca.b) * t,
        1.0,
    )
}

fn mix_color(ca: Color, cb: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::new(
        ca.r + (cb.r - ca.r) * t,
        ca.g + (cb.g - ca.g) * t,
        ca.b + (cb.b - ca.b) * t,
        1.0,
    )
}

/// 确定性哈希 → [0, 1)（纯渲染，不影响模拟）。
fn hash01(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32)
        .wrapping_mul(0x9E37_79B1)
        ^ (y as u32).wrapping_mul(0x85EB_CA77)
        ^ seed.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0x00FF_FFFF) as f32 / 0x0100_0000 as f32
}

/// 平滑 value noise（双线性 + smoothstep）：产生成片的地形（不是逐格噪点）。
fn value_noise(x: f32, y: f32, seed: u32) -> f32 {
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);
    let v00 = hash01(x0, y0, seed);
    let v10 = hash01(x0 + 1, y0, seed);
    let v01 = hash01(x0, y0 + 1, seed);
    let v11 = hash01(x0 + 1, y0 + 1, seed);
    let a = v00 + (v10 - v00) * sx;
    let b = v01 + (v11 - v01) * sx;
    a + (b - a) * sy
}

thread_local! {
    /// 1×1 白纹理：`draw_mesh` 需要一个纹理，顶点色会与它相乘（白 = 原色）。
    static WHITE_TEX: std::cell::RefCell<Option<Texture2D>> =
        const { std::cell::RefCell::new(None) };
}

fn white_texture() -> Texture2D {
    WHITE_TEX.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            let img = Image::gen_image_color(1, 1, WHITE);
            let tex = Texture2D::from_image(&img);
            tex.set_filter(FilterMode::Nearest);
            *slot = Some(tex);
        }
        slot.as_ref().expect("initialized").clone()
    })
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 连续地物覆盖率 `[矿, 水, 岩]`：对占用网格做世界坐标锚定的平滑卷积。
/// 相比逐格圆斑，卷积的是**整片连通区域**，边界跟随矿田/湖岸形状。
fn feature_coverage(gx: f32, gy: f32, map: &MapData, ore: &[u32]) -> [f32; 3] {
    // 地物格占用场先做世界坐标锚定的平滑卷积，再融入连续地形网格。
    // 不取逐格圆斑的 max/并集（会形成一串圆泡泡），而是平滑连通矿田/湖泊的整体 mask。
    let (mut ore_sum, mut water_sum, mut rock_sum, mut weight_sum) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let ix = gx.floor() as i32;
    let iy = gy.floor() as i32;
    for cy in (iy - 2)..=(iy + 2) {
        for cx in (ix - 2)..=(ix + 2) {
            let (dx, dy) = (gx - (cx as f32 + 0.5), gy - (cy as f32 + 0.5));
            let d2 = dx * dx + dy * dy;
            // 紧凑平滑核近似 Gaussian；邻格的权重相加形成连贯、不规则的岸线。
            let q = (1.0 - d2 / 2.25).max(0.0);
            let weight = q * q;
            weight_sum += weight;
            if cx < 0 || cy < 0 || cx >= map.w as i32 || cy >= map.h as i32 {
                continue;
            }
            let idx = cy as usize * map.w as usize + cx as usize;
            if ore.get(idx).copied().unwrap_or(0) > 0 {
                ore_sum += weight;
            } else if map.walk[idx] == 0 {
                let border = cx.min(cy).min(map.w as i32 - 1 - cx).min(map.h as i32 - 1 - cy);
                if border <= 3 {
                    water_sum += weight;
                } else {
                    rock_sum += weight;
                }
            } else if map.build[idx] == 0 {
                water_sum += weight;
            }
        }
    }
    let denom = weight_sum.max(1e-5);
    // 世界坐标锚定的微扰，打破过于平滑/机械的生物群系边缘。
    let edge = (value_noise(gx * 0.37, gy * 0.37, 811) - 0.5) * 0.12
        + (value_noise(gx * 0.92, gy * 0.92, 823) - 0.5) * 0.10;
    // 覆盖率过阈值就快速进入实体色（不是大范围透明晕染），同时阈值受世界噪声
    // 扰动，边界不呈几何圆弧。
    let ore_cover = smoothstep(0.20 + edge, 0.40 + edge, ore_sum / denom);
    let water_cover = smoothstep(0.20 + edge, 0.40 + edge, water_sum / denom);
    let rock_cover = smoothstep(0.20 + edge, 0.40 + edge, rock_sum / denom);

    [ore_cover, water_cover, rock_cover]
}

/// 连续地形配色（**浮点坐标**采样；相邻顶点颜色连续，没有逐格跳变）。
fn terrain_color(gx: f32, gy: f32, map: &MapData, ore: &[u32]) -> Color {
    let n = value_noise(gx * 0.055, gy * 0.055, 7) * 0.55
        + value_noise(gx * 0.13, gy * 0.13, 19) * 0.25
        + value_noise(gx * 0.34, gy * 0.34, 23) * 0.20;
    let mut c = if n < 0.36 {
        mix(art::GRASS[1], art::GRASS[4], n / 0.36)
    } else if n < 0.46 {
        mix(art::GRASS[4], art::SAND[1], (n - 0.36) / 0.10)
    } else if n < 0.58 {
        mix(art::SAND[1], art::SAND[3], (n - 0.46) / 0.12)
    } else if n < 0.68 {
        mix(art::SAND[3], art::HILL[1], (n - 0.58) / 0.10)
    } else {
        mix(art::HILL[1], art::HILL[3], ((n - 0.68) / 0.32).min(1.0))
    };
    let tint = 0.95
        + value_noise(gx * 0.27, gy * 0.27, 43) * 0.07
        + value_noise(gx * 0.95, gy * 0.95, 61) * 0.05;
    c = Color::new(c.r * tint, c.g * tint, c.b * tint, 1.0);

    let [ore_cover, water_cover, rock_cover] = feature_coverage(gx, gy, map, ore);
    if ore_cover > 0.0 {
        mix_color(
            c,
            art::c(if value_noise(gx * 0.45, gy * 0.45, 903) > 0.5 {
                art::ORE[2]
            } else {
                art::ORE[1]
            }),
            ore_cover,
        )
    } else if water_cover > 0.0 {
        mix_color(c, art::c(art::WATER[1]), water_cover)
    } else if rock_cover > 0.0 {
        mix_color(c, art::c(art::ROCK[0]), rock_cover)
    } else {
        c
    }
}

fn to_rgba(c: Color) -> [u8; 4] {
    [
        (c.r.clamp(0.0, 1.0) * 255.0) as u8,
        (c.g.clamp(0.0, 1.0) * 255.0) as u8,
        (c.b.clamp(0.0, 1.0) * 255.0) as u8,
        255,
    ]
}

/// 当前视野裁切后的地面格范围 `(x0, y0, x1, y1)`，右/下界为排他。
/// 分别计算 x/y 轴范围，不能混用：等轴视野常是非正方形。
fn visible_ground_bounds(
    view: (f32, f32, f32, f32),
    map: &MapData,
) -> (i32, i32, i32, i32) {
    let (vx0, vy0, vx1, vy1) = view;
    (
        (vx0.floor() as i32 - 2).max(0),
        (vy0.floor() as i32 - 2).max(0),
        (vx1.ceil() as i32 + 2).min(map.w as i32),
        (vy1.ceil() as i32 + 2).min(map.h as i32),
    )
}

// ---- PF8：地面 16×16 分块网格缓存 ----------------------------------------

/// 分块边长（格）。
const CHUNK_CELLS: u32 = 16;
// 地形网格细分数由可见包围盒面积按原公式每帧求出（缓存键含分辨率）。

/// 分块缓存：地形网格（世界等轴坐标）/ 等值线 / 地表点缀三组 Mesh。
struct GroundChunk {
    terrain: Mesh,
    contour: Mesh,
    decor: Mesh,
}

/// 地面分块缓存。
///
/// 顶点存为当前相机下的**屏幕像素坐标**（与旧逐帧构建完全同一套 `IsoCam::project`
/// 运算，保证像素等价）。相机平移在等轴整数像素布局下等价于整体整数像素平移，
/// 因此只就地平移已缓存顶点；缩放/窗口尺寸变化才重建分块。
pub struct GroundCache {
    w: u32,
    h: u32,
    map_id: (usize, usize, usize),
    zoom_k: f32,
    subdiv: i32,
    screen: (f32, f32),
    pan_x: i32,
    pan_y: i32,
    last_ore: Vec<u32>,
    chunks: std::collections::HashMap<(u32, u32), GroundChunk>,
}

impl GroundCache {
    pub fn new() -> Self {
        GroundCache {
            w: 0,
            h: 0,
            map_id: (0, 0, 0),
            zoom_k: 0.0,
            subdiv: 0,
            screen: (0.0, 0.0),
            pan_x: 0,
            pan_y: 0,
            last_ore: Vec::new(),
            chunks: std::collections::HashMap::new(),
        }
    }

    /// 同步地图/缩放/相机/矿量：矿量变化只标脏变化格所在的分块。
    fn sync(
        &mut self,
        map: &MapData,
        ore: &[u32],
        iso: &art::IsoCam,
        screen: (f32, f32),
        subdiv: i32,
    ) {
        let zoom_k = iso.zoom / 64.0;
        let pan_x = ((iso.cx - iso.cy) * art::HW * zoom_k).floor() as i32;
        let pan_y = ((iso.cx + iso.cy) * art::HH * zoom_k).floor() as i32;
        let map_id = (
            map.walk.as_ptr() as usize,
            map.build.as_ptr() as usize,
            map.ore.as_ptr() as usize,
        );
        if self.w != map.w
            || self.h != map.h
            || self.map_id != map_id
            || self.zoom_k != zoom_k
            || self.subdiv != subdiv
            || self.screen != screen
        {
            self.w = map.w;
            self.h = map.h;
            self.map_id = map_id;
            self.zoom_k = zoom_k;
            self.subdiv = subdiv;
            self.screen = screen;
            self.pan_x = pan_x;
            self.pan_y = pan_y;
            self.last_ore.clear();
            self.last_ore.extend_from_slice(ore);
            self.chunks.clear();
            return;
        }
        if self.last_ore.len() != ore.len() {
            self.last_ore.clear();
            self.last_ore.extend_from_slice(ore);
            self.chunks.clear();
        } else {
            for idx in 0..ore.len() {
                if ore[idx] != self.last_ore[idx] {
                    self.last_ore[idx] = ore[idx];
                    let x = idx as u32 % map.w;
                    let y = idx as u32 / map.w;
                    self.chunks.remove(&(x / CHUNK_CELLS, y / CHUNK_CELLS));
                }
            }
        }
        // 相机平移 = 整数像素整体位移：原地平移所有已缓存分块顶点。
        let dx = (self.pan_x - pan_x) as f32;
        let dy = (self.pan_y - pan_y) as f32;
        if dx != 0.0 || dy != 0.0 {
            let shift = |m: &mut Mesh| {
                for v in &mut m.vertices {
                    v.position.x += dx;
                    v.position.y += dy;
                }
            };
            for chunk in self.chunks.values_mut() {
                shift(&mut chunk.terrain);
                shift(&mut chunk.contour);
                shift(&mut chunk.decor);
            }
            self.pan_x = pan_x;
            self.pan_y = pan_y;
        }
    }
}

fn chunk_mesh(verts: Vec<Vertex>, indices: Vec<u16>) -> Mesh {
    Mesh { vertices: verts, indices, texture: Some(white_texture()) }
}

fn push_vertex(verts: &mut Vec<Vertex>, x: f32, y: f32, rgba: [u8; 4]) {
    verts.push(Vertex {
        position: Vec3::new(x, y, 0.0),
        uv: Vec2::ZERO,
        color: rgba,
        normal: Vec4::ZERO,
    });
}

/// 与 macroquad `draw_rectangle` 同拓扑的四边形。
fn append_rect(verts: &mut Vec<Vertex>, indices: &mut Vec<u16>, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
    if verts.len() + 4 > u16::MAX as usize {
        return;
    }
    let base = verts.len() as u16;
    push_vertex(verts, x, y, rgba);
    push_vertex(verts, x + w, y, rgba);
    push_vertex(verts, x + w, y + h, rgba);
    push_vertex(verts, x, y + h, rgba);
    indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

/// 与 macroquad `draw_line` 同几何/拓扑的线段四边形。
fn append_line(
    verts: &mut Vec<Vertex>,
    indices: &mut Vec<u16>,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    thickness: f32,
    rgba: [u8; 4],
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let nx = -dy;
    let ny = dx;
    let tlen = (nx * nx + ny * ny).sqrt() / (thickness * 0.5);
    if tlen < f32::EPSILON || verts.len() + 4 > u16::MAX as usize {
        return;
    }
    let tx = nx / tlen;
    let ty = ny / tlen;
    let base = verts.len() as u16;
    push_vertex(verts, x1 + tx, y1 + ty, rgba);
    push_vertex(verts, x1 - tx, y1 - ty, rgba);
    push_vertex(verts, x2 + tx, y2 + ty, rgba);
    push_vertex(verts, x2 - tx, y2 - ty, rgba);
    indices.extend_from_slice(&[base, base + 1, base + 2, base + 2, base + 1, base + 3]);
}

/// 与 macroquad `draw_circle`（`draw_poly` 20 边）同几何/拓扑的圆多边形。
fn append_circle(
    verts: &mut Vec<Vertex>,
    indices: &mut Vec<u16>,
    x: f32,
    y: f32,
    r: f32,
    rgba: [u8; 4],
) {
    let sides = 20u8;
    if verts.len() + sides as usize + 2 > u16::MAX as usize {
        return;
    }
    let base = verts.len() as u16;
    push_vertex(verts, x, y, rgba);
    for i in 0..=sides {
        let rx = (i as f32 / sides as f32 * std::f32::consts::PI * 2.0 + 0.0f32).cos();
        let ry = (i as f32 / sides as f32 * std::f32::consts::PI * 2.0 + 0.0f32).sin();
        push_vertex(verts, x + r * rx, y + r * ry, rgba);
        if i != sides {
            indices.extend_from_slice(&[base, base + i as u16 + 1, base + i as u16 + 2]);
        }
    }
}

fn build_chunk(
    map: &MapData,
    ore: &[u32],
    ccx: u32,
    ccy: u32,
    iso: &art::IsoCam,
    screen: (f32, f32),
    subdiv: i32,
) -> GroundChunk {
    let cx0 = ccx * CHUNK_CELLS;
    let cy0 = ccy * CHUNK_CELLS;
    let cx1 = (cx0 + CHUNK_CELLS).min(map.w);
    let cy1 = (cy0 + CHUNK_CELLS).min(map.h);
    if cx0 >= map.w || cy0 >= map.h {
        return GroundChunk {
            terrain: chunk_mesh(Vec::new(), Vec::new()),
            contour: chunk_mesh(Vec::new(), Vec::new()),
            decor: chunk_mesh(Vec::new(), Vec::new()),
        };
    }
    let step = 1.0 / subdiv as f32;
    let nx = ((cx1 - cx0) as i32) * subdiv + 1;
    let ny = ((cy1 - cy0) as i32) * subdiv + 1;
    let mut vertices: Vec<Vertex> = Vec::with_capacity((nx * ny) as usize);
    let mut covers: Vec<[f32; 3]> = Vec::with_capacity((nx * ny) as usize);
    let mut spos: Vec<(f32, f32)> = Vec::with_capacity((nx * ny) as usize);
    for j in 0..ny {
        for i in 0..nx {
            let gx = cx0 as f32 + i as f32 * step;
            let gy = cy0 as f32 + j as f32 * step;
            let (px, py) = iso.project(screen, gx, gy, 0.0);
            covers.push(feature_coverage(gx, gy, map, ore));
            spos.push((px, py));
            push_vertex(&mut vertices, px, py, to_rgba(terrain_color(gx, gy, map, ore)));
        }
    }
    let mut indices: Vec<u16> = Vec::with_capacity((nx * ny * 6) as usize);
    for j in 0..(ny - 1) {
        for i in 0..(nx - 1) {
            let a = (j * nx + i) as u16;
            let b = a + 1;
            let c = ((j + 1) * nx + i) as u16;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    let terrain = chunk_mesh(vertices, indices);

    // 等值线（与旧 draw_feature_contours 相同的屏幕坐标与线宽）。
    let mut cverts: Vec<Vertex> = Vec::new();
    let mut cidx: Vec<u16> = Vec::new();
    let styles = [
        (0usize, 0.5, art::c(art::ORE[0])),
        (1usize, 0.5, art::c(art::WATER[0])),
        (2usize, 0.5, art::c(art::ROCK[0])),
    ];
    for (layer, threshold, color) in styles {
        let rgba: [u8; 4] = color.into();
        for y in 0..ny - 1 {
            for x in 0..nx - 1 {
                let a = (y * nx + x) as usize;
                let b = a + 1;
                let c = ((y + 1) * nx + x) as usize;
                let d = c + 1;
                let edges = [(a, b), (b, d), (d, c), (c, a)];
                let mut hits = [(0.0f32, 0.0f32); 4];
                let mut count = 0usize;
                for (i0, i1) in edges {
                    let v0 = covers[i0][layer];
                    let v1 = covers[i1][layer];
                    if (v0 < threshold && v1 >= threshold)
                        || (v1 < threshold && v0 >= threshold)
                    {
                        let t = ((threshold - v0) / (v1 - v0)).clamp(0.0, 1.0);
                        let p0 = spos[i0];
                        let p1 = spos[i1];
                        hits[count] = (
                            p0.0 + (p1.0 - p0.0) * t,
                            p0.1 + (p1.1 - p0.1) * t,
                        );
                        count += 1;
                    }
                }
                if count == 2 {
                    append_line(&mut cverts, &mut cidx, hits[0].0, hits[0].1, hits[1].0, hits[1].1, 1.15, rgba);
                } else if count == 4 {
                    append_line(&mut cverts, &mut cidx, hits[0].0, hits[0].1, hits[1].0, hits[1].1, 1.15, rgba);
                    append_line(&mut cverts, &mut cidx, hits[2].0, hits[2].1, hits[3].0, hits[3].1, 1.15, rgba);
                }
            }
        }
    }
    let contour = chunk_mesh(cverts, cidx);

    // 地表点缀（矿粒 / 颗粒 / 草簇 / 碎石 / 短脊线）——逐调用复刻旧屏幕坐标。
    let mut dverts: Vec<Vertex> = Vec::new();
    let mut didx: Vec<u16> = Vec::new();
    for cy in cy0..cy1 {
        for cx in cx0..cx1 {
            let idx = (cy * map.w + cx) as usize;
            let remain = ore.get(idx).copied().unwrap_or(0);
            let gx = cx as f32;
            let gy = cy as f32;
            if remain > 0 {
                let init = map.ore.get(idx).copied().unwrap_or(remain).max(1);
                let frac = (remain as f32 / init as f32).clamp(0.0, 1.0);
                let p0 = iso.project(screen, gx, gy, 0.0);
                if frac > 0.0 && hash01(cx as i32, cy as i32, 500) < 0.45 * frac {
                    let hx = hash01(cx as i32, cy as i32, 501);
                    let hy = hash01(cy as i32, cx as i32, 502);
                    let rgba: [u8; 4] = art::c(art::ORE[0]).into();
                    append_circle(
                        &mut dverts,
                        &mut didx,
                        p0.0 + (hx - 0.5) * 12.0,
                        p0.1 + (hy - 0.5) * 7.0,
                        0.8,
                        rgba,
                    );
                }
                continue;
            }
            let (p0x, p0y) = iso.project(screen, gx, gy, 0.0);
            let p0 = (p0x.round(), p0y.round());
            let n = value_noise(gx * 0.055, gy * 0.055, 7) * 0.75
                + value_noise(gx * 0.13, gy * 0.13, 19) * 0.25;
            for kk in 0..3i32 {
                let hx = hash01(cx as i32, cy as i32, 200 + kk as u32);
                let hy = hash01(cy as i32, cx as i32, 300 + kk as u32);
                let (sx, sy) = ((hx - 0.5) * 14.0, (hy - 0.5) * 8.0);
                let base = terrain_color(gx + hx * 0.8, gy + hy * 0.8, map, ore);
                let m = 0.90 + 0.18 * hash01(cx as i32, cy as i32, 400 + kk as u32);
                let col = Color::new(base.r * m, base.g * m, base.b * m, 1.0);
                let rgba: [u8; 4] = col.into();
                append_rect(
                    &mut dverts,
                    &mut didx,
                    (p0.0 + sx).round(),
                    (p0.1 + sy).round(),
                    1.0,
                    1.0,
                    rgba,
                );
            }
            let h = hash01(cx as i32, cy as i32, 71);
            let (ox, oy) = (
                (h - 0.5) * 10.0,
                (hash01(cy as i32, cx as i32, 97) - 0.5) * 6.0,
            );
            if n < 0.40 {
                if h < 0.34 {
                    let rgba: [u8; 4] = art::c(art::GRASS[5]).into();
                    append_line(
                        &mut dverts,
                        &mut didx,
                        (p0.0 + ox).round(),
                        (p0.1 + oy).round(),
                        (p0.0 + ox + 1.6).round(),
                        (p0.1 + oy - 2.2).round(),
                        1.0,
                        rgba,
                    );
                }
            } else if n < 0.58 {
                if h < 0.22 {
                    let rgba: [u8; 4] = art::c(art::DIRT[3]).into();
                    append_circle(&mut dverts, &mut didx, p0.0 + ox, p0.1 + oy, 0.9, rgba);
                } else if h > 0.90 {
                    let rgba: [u8; 4] = art::c(art::SAND[0]).into();
                    append_line(
                        &mut dverts,
                        &mut didx,
                        p0.0 + ox,
                        p0.1 + oy,
                        p0.0 + ox + 2.0,
                        p0.1 + oy - 1.6,
                        1.0,
                        rgba,
                    );
                }
            } else if h < 0.40 {
                let rgba: [u8; 4] = art::c(art::HILL[0]).into();
                append_line(
                    &mut dverts,
                    &mut didx,
                    p0.0 + ox,
                    p0.1 + oy,
                    p0.0 + ox + 4.0,
                    p0.1 + oy - 1.2,
                    1.2,
                    rgba,
                );
            }
        }
    }
    let decor = chunk_mesh(dverts, didx);
    GroundChunk { terrain, contour, decor }
}

/// 地面：**连续地形网格**（顶点色渐变）+ 地物/点缀。
///
/// PF8：地形按 16×16 格分块缓存为 Mesh；每帧只画可见分块，不重算顶点颜色/地物。

fn draw_ground(scene: &Scene) {
    let Scene { map, ui, ore, ground, .. } = scene;
    let (sw, sh) = (screen_width(), screen_height());
    let iso = ui.camera.iso();
    let (cx0, cy0, cx1, cy1) =
        visible_ground_bounds(ui.camera.view_world_rect((sw, sh)), map);

    // 地图外 = 近黑虚空（不是水）：视口贴边时不会和水域混淆成"湖"。
    // 虚空用默认材质画，避免被地形量化拉成某个地形色。
    draw_rectangle(0.0, 0.0, sw, sh, art::c(0x0a0d10));

    // 地面阶段整体走像素化材质：网格/颗粒/草丛/海岸线/等值线统一量化 + 抖动。
    let terrain_mat = terrain::terrain_material();
    if let Some(m) = &terrain_mat {
        gl_use_material(m);
    }

    let area = ((cx1 - cx0).max(1) * (cy1 - cy0).max(1)) as f32;
    let subdiv = ((40_000.0 / area).sqrt().floor() as i32).clamp(1, 4);
    let mut g = ground.borrow_mut();
    g.sync(map, ore, &iso, (sw, sh), subdiv);
    let chunk_x0 = (cx0.max(0) as u32) / CHUNK_CELLS;
    let chunk_y0 = (cy0.max(0) as u32) / CHUNK_CELLS;
    let chunk_x1 = ((cx1.max(1) as u32).saturating_sub(1)) / CHUNK_CELLS;
    let chunk_y1 = ((cy1.max(1) as u32).saturating_sub(1)) / CHUNK_CELLS;
    let mut visible_chunks: Vec<(u32, u32)> = Vec::new();
    for ccy in chunk_y0..=chunk_y1 {
        for ccx in chunk_x0..=chunk_x1 {
            visible_chunks.push((ccx, ccy));
            if !g.chunks.contains_key(&(ccx, ccy)) {
                let chunk = build_chunk(map, ore, ccx, ccy, &iso, (sw, sh), subdiv);
                g.chunks.insert((ccx, ccy), chunk);
            }
        }
    }
    // 1) 所有可见分块的地形网格
    for key in &visible_chunks {
        if let Some(c) = g.chunks.get(key) {
            draw_mesh(&c.terrain);
        }
    }
    // 2) 等值线
    for key in &visible_chunks {
        if let Some(c) = g.chunks.get(key) {
            draw_mesh(&c.contour);
        }
    }
    // 3) 地表点缀
    for key in &visible_chunks {
        if let Some(c) = g.chunks.get(key) {
            draw_mesh(&c.decor);
        }
    }
    drop(g);

    // 海岸线：地图四周描一圈浅色边界，明确「这里是地图边界」。
    {
        let edge = Color::new(0.35, 0.52, 0.6, 0.85);
        let (w, h) = (map.w as f32, map.h as f32);
        let corners = [
            iso.project((sw, sh), 0.0, 0.0, 0.0),
            iso.project((sw, sh), w, 0.0, 0.0),
            iso.project((sw, sh), w, h, 0.0),
            iso.project((sw, sh), 0.0, h, 0.0),
        ];
        for i in 0..4 {
            let a = corners[i];
            let b = corners[(i + 1) % 4];
            draw_line(a.0, a.1, b.0, b.1, 2.0, edge);
        }
    }

    if terrain_mat.is_some() {
        gl_use_default_material();
    }
}

/// 图标用：按条目类别推导 `is_unit`，其余同 [`sprite_key`]。
pub fn sprite_key_for_icon(def: Option<&engine::ruleset::ItemDef>) -> Option<&'static str> {
    let is_unit = def.map(|d| !d.is_structure()).unwrap_or(false);
    sprite_key(def, is_unit)
}

/// 这一帧用哪套离线精灵（`None` = 程序化几何）。
///
/// 判定按**规则表字段**而不是 id / 名字（与 `art::building_for` 同源），
/// 返回值是 `assets/sprites/<key>/` 的目录名，也是 `sprites_meta::meta` 的 key。
fn sprite_key(def: Option<&engine::ruleset::ItemDef>, is_unit: bool) -> Option<&'static str> {
    let d = def?;
    if is_unit {
        if d.mine_ore.is_some() {
            Some("miner")
        } else if d.can_deploy {
            Some("mcv")
        } else if d.category == ItemCategory::Infantry {
            Some("infantry")
        } else if d.category == ItemCategory::Vehicle && d.weapon.is_some() {
            Some("tank")
        } else {
            None
        }
    } else if d.is_conyard {
        Some("conyard")
    } else if d.is_refinery {
        Some("refinery")
    } else if d.produces == Some(ItemCategory::Infantry) {
        Some("barracks")
    } else if d.produces == Some(ItemCategory::Vehicle) {
        Some("war_factory")
    } else if d.power > 0 {
        Some("power_plant")
    } else if d.is_anti_tank_turret() {
        Some("anti_tank_turret")
    } else if d.is_defense() {
        Some("bunker")
    } else {
        None
    }
}

/// 实体：等轴网格渲染（建筑/单位同一套几何）+ 血条 + 选中框 + 悬停提示。
/// 深度按 `gx + gy + 占地` 升序（远 → 近），这是等轴「近压远」的唯一依据。
fn draw_entities(scene: &Scene) {
    let Scene { obs, rules, ui, facings, turrets, disp, .. } = scene;
    let (sw, sh) = (screen_width(), screen_height());
    let Some(obs) = obs else { return };
    let iso = ui.camera.iso();

    struct Item {
        depth: f32,
        id: u64,
        owner: u8,
        kind: u32,
        gx: f32,
        gy: f32,
        hp: i64,
        is_unit: bool,
        /// 本席位的主生产建筑（画金色菱形标记）。
        primary: bool,
        fw: f32,
        fh: f32,
        /// 在建进度（MCV → 建造厂过渡态）：建筑上方直接显示，不必点选。
        constructing: Option<protocol::ConstructionView>,
                sprite: Option<&'static str>,
        /// 正在移动（决定履带帧是否推进）。
        moving: bool,
    }
    let mut items: Vec<Item> = Vec::with_capacity(obs.entities.len());
    for e in &obs.entities {
        // 显示坐标优先用平滑值（渲染层）；缺失时退回权威格。
        let (gx, gy) = disp
            .get(&e.id)
            .copied()
            .unwrap_or_else(|| (art::fixed_to_grid(e.pos_x), art::fixed_to_grid(e.pos_y)));
        let def = rules.items.get(&e.kind);
        let (fw, fh) = def
            .map(|d| (d.footprint.0 as f32, d.footprint.1 as f32))
            .unwrap_or((1.0, 1.0));
        let is_unit = def
            .map(|d| !d.is_structure())
            .unwrap_or(true);
        // 履带帧只在「显示位置落后于权威位置」时推进（停下就回第 0 帧）。
        let moving = (gx - art::fixed_to_grid(e.pos_x)).abs() > 0.02
            || (gy - art::fixed_to_grid(e.pos_y)).abs() > 0.02;
        items.push(Item {
            depth: art::depth_key(gx, gy, fw, fh),
            id: e.id,
            owner: e.owner,
            kind: e.kind,
            gx,
            gy,
            hp: e.hp,
            is_unit,
            primary: e.primary,
            fw,
            fh,
            constructing: e.constructing,
            sprite: sprite_key(def, is_unit),
            moving,
        });
    }
    items.sort_by(|a, b| {
        a.depth
            .partial_cmp(&b.depth)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.id.cmp(&b.id))
    });

    for it in &items {
        // 落影
        let (cx, cy) = iso.project((sw, sh), it.gx + it.fw / 2.0, it.gy + it.fh / 2.0, 0.0);
        let rx = (it.fw + it.fh) * 0.5 * 16.0 * (ui.camera.zoom / 64.0);
        let ry = (it.fw + it.fh) * 0.5 * 8.0 * (ui.camera.zoom / 64.0);
        draw_ellipse(cx, cy, rx, ry, 0.0, Color::new(0.03, 0.04, 0.05, 0.35));

        // 有烘焙精灵就贴图，否则退回程序化几何（同一套投影与锚点）。
        let k = ui.camera.zoom / 64.0;
        let frame = if it.moving {
            ((get_time() * 10.0 + it.id as f64 * 0.37) as usize) as u8
        } else {
            0
        };
        let drawn = match (scene.sprites, it.sprite) {
            (Some(sp), Some(key)) => {
                let dir = if it.is_unit { facings.peek(it.id) } else { 0 };
                // 炮塔独立朝向：车体按位移转、炮塔按瞄准转（RA2 手感）
                let turret = if it.is_unit { turrets.peek(it.id) } else { 0 };
                sp.draw(key, it.owner, dir, turret, frame, cx, cy, k)
            }
            _ => false,
        };
        if !drawn {
            // PF12：程序化回退几何按 (模型, 朝向, 阵营) 缓存已排序面列表。
            let def = rules.items.get(&it.kind);
            let (model_id, yaw8) = if it.is_unit {
                let id = if def.map(|d| d.mine_ore.is_some()).unwrap_or(false) {
                    art::MODEL_HARVESTER
                } else if def.map(|d| d.can_deploy).unwrap_or(false) {
                    art::MODEL_HARVESTER // MCV：复用矿车底盘（车头感）
                } else if def
                    .map(|d| d.category == engine::ruleset::ItemCategory::Infantry)
                    .unwrap_or(false)
                {
                    art::MODEL_INFANTRY
                } else {
                    art::MODEL_TANK
                };
                (id, facings.peek(it.id))
            } else {
                (it.kind, 0u8)
            };
            art::draw_model(
                &iso,
                (sw, sh),
                model_id,
                || if it.is_unit {
                    match model_id {
                        art::MODEL_HARVESTER => art::harvester(0),
                        art::MODEL_INFANTRY => art::infantry(0),
                        _ => art::tank(0),
                    }
                } else {
                    art::building_for(it.kind, rules)
                },
                (it.gx, it.gy),
                it.owner,
                1.0,
                yaw8,
            );
        }

        // 血条（屏幕空间，画在体块上方）
        let max_hp = rules.items.get(&it.kind).map(|d| d.hp).unwrap_or(it.hp.max(1));
        let frac = (it.hp as f32 / max_hp as f32).clamp(0.0, 1.0);
        let top_z = if it.is_unit { 0.9 } else { 1.0 };
        let (hx, hy) = iso.project((sw, sh), it.gx + it.fw / 2.0, it.gy + it.fh / 2.0, top_z);
        let bw = (it.fw.max(1.0) * ui.camera.zoom * 0.5).max(14.0);
        let bh = 3.0;
        draw_rectangle(hx - bw / 2.0, hy - 8.0, bw, bh, Color::new(0.06, 0.07, 0.08, 0.85));
        let col = if frac > 0.6 {
            Color::new(0.35, 0.85, 0.4, 1.0)
        } else if frac > 0.3 {
            Color::new(0.95, 0.85, 0.25, 1.0)
        } else {
            Color::new(0.95, 0.3, 0.3, 1.0)
        };
        draw_rectangle(hx - bw / 2.0, hy - 8.0, bw * frac, bh, col);

        // 主生产建筑标记（金色小菱形 + 竖杆）
        if it.primary {
            let (mx0, my0) = iso.project(
                (sw, sh),
                it.gx + it.fw / 2.0,
                it.gy + it.fh / 2.0,
                if it.is_unit { 1.2 } else { 1.9 },
            );
            let gold = Color::new(0.98, 0.82, 0.25, 0.98);
            let dark = Color::new(0.06, 0.05, 0.02, 0.95);
            draw_line(mx0, my0 - 2.0, mx0, my0 - 12.0, 1.6, dark);
            let pts = [
                Vec2::new(mx0, my0 - 20.0),
                Vec2::new(mx0 + 7.0, my0 - 15.0),
                Vec2::new(mx0, my0 - 10.0),
                Vec2::new(mx0 - 7.0, my0 - 15.0),
            ];
            draw_triangle(pts[0], pts[1], pts[2], gold);
            draw_triangle(pts[0], pts[2], pts[3], gold);
        }

        // 在建进度：**直接画在建筑上方**（不用点选；基地展开时最有用）
        if let Some(cv) = it.constructing {
            let frac = if cv.total == 0 {
                0.0
            } else {
                (cv.progress as f32 / cv.total as f32).clamp(0.0, 1.0)
            };
            let (bx, by) = iso.project(
                (sw, sh),
                it.gx + it.fw / 2.0,
                it.gy + it.fh / 2.0,
                top_z + 0.55,
            );
            let w = (it.fw.max(1.0) * ui.camera.zoom * 0.6).max(52.0);
            let h = 5.0;
            draw_rectangle(bx - w / 2.0, by, w, h, Color::new(0.06, 0.07, 0.08, 0.9));
            draw_rectangle(
                bx - w / 2.0,
                by,
                w * frac,
                h,
                Color::new(0.85, 0.7, 0.23, 1.0),
            );
            draw_rectangle_lines(
                bx - w / 2.0,
                by,
                w,
                h,
                1.0,
                Color::new(0.55, 0.45, 0.15, 0.9),
            );
            let pct = (frac * 100.0).round() as i64;
            let label = l10n::fmt_lang(scene.lang, "constructing_pct", &[&pct.to_string()]);
            let dim = l10n::measure(scene.font, &label, 12.0);
            draw_rectangle(
                bx - dim.width / 2.0 - 4.0,
                by - 15.0,
                dim.width + 8.0,
                15.0,
                Color::new(0.0, 0.0, 0.0, 0.72),
            );
            l10n::text(
                scene.font,
                &label,
                bx - dim.width / 2.0,
                by - 4.0,
                12.0,
                Color::new(0.95, 0.85, 0.5, 1.0),
            );
        }

        // 选中：脚下菱形描边
        if ui.selection.contains(&it.id) {
            let pts = [
                iso.project((sw, sh), it.gx, it.gy, 0.0),
                iso.project((sw, sh), it.gx + it.fw, it.gy, 0.0),
                iso.project((sw, sh), it.gx + it.fw, it.gy + it.fh, 0.0),
                iso.project((sw, sh), it.gx, it.gy + it.fh, 0.0),
            ];
            for i in 0..4 {
                let a = pts[i];
                let b = pts[(i + 1) % 4];
                draw_line(a.0, a.1, b.0, b.1, 2.0, Color::new(1.0, 1.0, 1.0, 0.95));
            }
        }
    }

    // 悬停提示（鼠标格 → 实体）
    let hover = crate::input::screen_to_grid(&ui.camera, (sw, sh), ui.cursor.0, ui.cursor.1);
    if let Some(it) = items.iter().find(|it| {
        let (gx, gy) = (it.gx, it.gy);
        let (fx, fy) = (hover.x as f32, hover.y as f32);
        fx >= gx && fx < gx + it.fw && fy >= gy && fy < gy + it.fh
    }) {
        if let Some(def) = rules.items.get(&it.kind) {
            let text = l10n::fmt_lang(
                scene.lang,
                "render_hover_tip",
                &[
                    l10n::item_name(scene.lang, def),
                    l10n::ui(scene.lang, "hp"),
                    &it.hp.to_string(),
                    &def.hp.max(1).to_string(),
                    &it.owner.to_string(),
                ],
            );
            let dim = l10n::measure(scene.font, &text, 16.0);
            let (tx, ty) = (ui.cursor.0 + 16.0, ui.cursor.1 + 22.0);
            draw_rectangle(tx - 6.0, ty - 15.0, dim.width + 12.0, 22.0, Color::new(0.0, 0.0, 0.0, 0.78));
            l10n::text(scene.font, &text, tx, ty, 16.0, WHITE);
        }
    }
}

/// 放置预览：合法绿框 / **非法格红框**（等轴菱形 footprint；渲染层提示，引擎权威）。
/// 开火画面特效：枪口焰 + 曳光弹轨迹 + 命中火花（所有带武器单位/防御建筑）。
///
/// 特效来自观察帧差分（冷却重置 = 开火），纯渲染、不进权威状态。
fn draw_shots(scene: &Scene) {
    let Some(obs) = scene.obs else { return };
    if scene.shots.is_empty() {
        return;
    }
    let screen = (screen_width(), screen_height());
    let iso = scene.ui.camera.iso();
    let life_ticks = crate::obs_cache::SHOT_FX_TICKS.max(1) as f32;
    for fx in scene.shots {
        let age = obs.tick.saturating_sub(fx.tick);
        if age >= crate::obs_cache::SHOT_FX_TICKS {
            continue;
        }
        let life = (1.0 - age as f32 / life_ticks).clamp(0.0, 1.0);
        let z = 0.60;
        let (sx, sy) = iso.project(screen, fx.from.0, fx.from.1, z);
        let (tx, ty) = iso.project(screen, fx.to.0, fx.to.1, z);

        // 曳光弹：外层暖色光晕 + 亮芯；按年龄向目标推进一段亮头。
        let width = if fx.heavy { 3.2 } else { 1.7 };
        let outer = if fx.heavy {
            Color::new(1.0, 0.55, 0.16, 0.55 * life)
        } else {
            Color::new(1.0, 0.76, 0.32, 0.42 * life)
        };
        let core = Color::new(1.0, 0.96, 0.80, 0.92 * life);
        draw_line(sx, sy, tx, ty, width * 2.4, outer);
        draw_line(sx, sy, tx, ty, width, core);
        let phase = ((age as f32 + 1.0) / life_ticks).clamp(0.0, 1.0);
        let head_t = (phase * 1.25).min(1.0);
        let tail_t = (head_t - 0.38).max(0.0);
        let hx = sx + (tx - sx) * head_t;
        let hy = sy + (ty - sy) * head_t;
        let bx = sx + (tx - sx) * tail_t;
        let by = sy + (ty - sy) * tail_t;
        if head_t > tail_t {
            draw_line(bx, by, hx, hy, width * 1.8, Color::new(1.0, 0.88, 0.55, 0.9 * life));
            draw_line(bx, by, hx, hy, width * 0.8, Color::new(1.0, 1.0, 0.92, life));
        }

        // 枪口焰：橙黄大光斑 + 白热核心（重武器更大）。
        let flash_r = if fx.heavy { 11.0 } else { 6.5 };
        let fr = flash_r * (0.55 + 0.45 * life);
        draw_circle(sx, sy, fr, Color::new(1.0, 0.68, 0.22, 0.78 * life));
        draw_circle(sx, sy, fr * 0.52, Color::new(1.0, 0.98, 0.86, 0.95 * life));
        // 枪口四向火星
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            draw_line(
                sx + dx * fr * 0.6,
                sy + dy * fr * 0.6,
                sx + dx * fr * 1.5,
                sy + dy * fr * 1.5,
                1.4,
                Color::new(1.0, 0.85, 0.45, 0.75 * life),
            );
        }

        // 命中火花：落点光斑 + 放射线（重武器更多/更长）。
        let hit_r = if fx.heavy { 7.0 } else { 4.2 } * (0.6 + 0.4 * life);
        draw_circle(tx, ty, hit_r, Color::new(1.0, 0.58, 0.20, 0.75 * life));
        draw_circle(tx, ty, hit_r * 0.45, Color::new(1.0, 0.97, 0.82, 0.9 * life));
        let rays = if fx.heavy { 8 } else { 5 };
        for i in 0..rays {
            let ang = i as f32 * std::f32::consts::TAU / rays as f32 + fx.from_id as f32 * 0.7;
            let (sn, cs) = ang.sin_cos();
            draw_line(
                tx + cs * hit_r * 0.7,
                ty + sn * hit_r * 0.7,
                tx + cs * hit_r * 2.1,
                ty + sn * hit_r * 2.1,
                1.3,
                Color::new(1.0, 0.72, 0.30, 0.7 * life),
            );
        }
    }
}

fn draw_ghost(scene: &Scene) {
    let Scene { obs, map, rules, ui, .. } = scene;
    let Some(item) = ui.placing else { return };
    let Some(def) = rules.items.get(&item) else { return };
    let (sw, sh) = (screen_width(), screen_height());
    let iso = ui.camera.iso();
    let at = screen_to_grid(&ui.camera, (sw, sh), ui.cursor.0, ui.cursor.1);
    // PF12：直接借用观察面的实体切片（不每帧 clone 全部实体）。
    let ents: &[EntityView] = obs.map(|o| o.entities.as_slice()).unwrap_or(&[]);
    let ok = placement_ok_with_ore(map, rules, ents, ui.slot, item, &at, scene.ore);
    let (fw, fh) = (def.footprint.0 as f32, def.footprint.1 as f32);
    let corner = |dx: f32, dy: f32| {
        iso.project((sw, sh), at.x as f32 + dx, at.y as f32 + dy, 0.0)
    };
    let pts = [corner(0.0, 0.0), corner(fw, 0.0), corner(fw, fh), corner(0.0, fh)];
    let (fill, edge) = if ok {
        (Color::new(0.20, 0.90, 0.30, 0.28), Color::new(0.20, 0.90, 0.30, 0.95))
    } else {
        (Color::new(0.95, 0.15, 0.15, 0.32), Color::new(0.95, 0.15, 0.15, 1.0))
    };
    draw_triangle(
        Vec2::new(pts[0].0, pts[0].1),
        Vec2::new(pts[1].0, pts[1].1),
        Vec2::new(pts[2].0, pts[2].1),
        fill,
    );
    draw_triangle(
        Vec2::new(pts[0].0, pts[0].1),
        Vec2::new(pts[2].0, pts[2].1),
        Vec2::new(pts[3].0, pts[3].1),
        fill,
    );
    for i in 0..4 {
        let a = pts[i];
        let b = pts[(i + 1) % 4];
        draw_line(a.0, a.1, b.0, b.1, if ok { 2.0 } else { 3.0 }, edge);
    }
}

/// 框选拖拽矩形（半透明白）。
fn draw_drag(scene: &Scene) {
    let Some((ax, ay)) = scene.ui.drag_from else { return };
    let (cx, cy) = scene.ui.cursor;
    let (x, y) = (ax.min(cx), ay.min(cy));
    let (w, h) = ((cx - ax).abs(), (cy - ay).abs());
    draw_rectangle(x, y, w, h, Color::new(1.0, 1.0, 1.0, 0.12));
    draw_rectangle_lines(x, y, w, h, 1.5, Color::new(1.0, 1.0, 1.0, 0.85));
}



/// 建造菜单：条目列表（第一版直接弹列表；灰 = 缺对应生产建筑，仅提示）。
fn draw_menu(scene: &Scene) {
    let Scene { obs, rules, ui, .. } = scene;
    let rows = menu_rows(rules);
    let panel_h = rows.len() as f32 * crate::input::MENU_ROW_H + 28.0;
    draw_rectangle(
        crate::input::MENU_X - 4.0,
        crate::input::MENU_Y - 24.0,
        crate::input::MENU_W + 8.0,
        panel_h,
        Color::new(0.0, 0.0, 0.0, 0.60),
    );
    // 标题（先画在面板内，避免被上方元素压住）
    l10n::text(
        scene.font,
        l10n::ui(scene.lang, "build_hint"),
        crate::input::MENU_X + 6.0,
        crate::input::MENU_Y - 4.0,
        16.0,
        Color::new(0.75, 0.8, 0.85, 1.0),
    );
    for (item, rect) in rows {
        let Some(def) = rules.items.get(&item) else { continue };
        let name = l10n::item_name(scene.lang, def);
        let has_producer = obs
            .map(|o| {
                o.entities.iter().any(|e| {
                    e.owner == ui.slot
                        && rules
                            .items
                            .get(&e.kind)
                            .map(|d| match def.category {
                                ItemCategory::Building | ItemCategory::Defense => d.is_conyard,
                                c => d.produces == Some(c),
                            })
                            .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        let row_color = if has_producer {
            Color::new(1.0, 1.0, 1.0, 0.92)
        } else {
            Color::new(1.0, 1.0, 1.0, 0.35)
        };
        if ui.placing == Some(item) {
            draw_rectangle(rect.0, rect.1, rect.2, rect.3, Color::new(0.25, 0.55, 1.00, 0.35));
        }
        draw_rectangle_lines(rect.0, rect.1, rect.2, rect.3, 1.0, Color::new(1.0, 1.0, 1.0, 0.25));
        l10n::text(
            scene.font,
            &format!("{name}  ${}", def.cost),
            rect.0 + 8.0,
            rect.1 + 24.0,
            20.0,
            row_color,
        );
    }
}

/// 生产队列条目（**服务端权威**：`Observation::production` 己方队列 +








/// 终局横幅（`EndState`：胜负/平 + reason + 每席位结果）；TCP 收尾无终局帧则提示。
fn draw_banner(scene: &Scene) {
    let (sw, sh) = (screen_width(), screen_height());
    let Some(end) = scene.end else {
        if scene.closed {
            draw_rectangle(sw / 2.0 - 320.0, sh / 2.0 - 60.0, 640.0, 120.0, Color::new(0.0, 0.0, 0.0, 0.85));
            draw_text("CONNECTION CLOSED", sw / 2.0 - 180.0, sh / 2.0 - 10.0, 40.0, WHITE);
            draw_text("(no end-state frame on the wire)", sw / 2.0 - 200.0, sh / 2.0 + 30.0, 20.0, GRAY);
        }
        return;
    };
    draw_rectangle(0.0, 0.0, sw, sh, Color::new(0.0, 0.0, 0.0, 0.45));
    draw_rectangle(sw / 2.0 - 360.0, sh / 2.0 - 160.0, 720.0, 320.0, Color::new(0.0, 0.0, 0.0, 0.88));

    let title = if scene.ui.spectator {
        winner_title(end, scene.teams)
    } else {
        match end.detail.get(&scene.ui.slot).map(|r| r.verdict) {
            Some(Verdict::Win) => "VICTORY".to_string(),
            Some(Verdict::Lose) => "DEFEAT".to_string(),
            Some(Verdict::Draw) => "DRAW".to_string(),
            None => winner_title(end, scene.teams),
        }
    };
    draw_text(&title, sw / 2.0 - 190.0, sh / 2.0 - 90.0, 64.0, Color::new(0.95, 0.85, 0.25, 1.0));

    for (i, (seat, res)) in end.detail.iter().enumerate() {
        let y = sh / 2.0 - 20.0 + i as f32 * 32.0;
        draw_text(
            &format!(
                "seat {}: {}",
                seat,
                engine::result_label(res.verdict, res.reason)
            ),
            sw / 2.0 - 280.0,
            y,
            28.0,
            owner_color(*seat, scene.ui.slot, scene.ui.spectator),
        );
    }
    draw_text(
        "press the window close button to exit",
        sw / 2.0 - 260.0,
        sh / 2.0 + 120.0,
        20.0,
        GRAY,
    );
}

/// 胜方标题：队伍数 < 席位数时显示 `TEAM n WINS`（1v4），否则 `WINNER: SEAT n`。
fn winner_title(end: &EndState, teams: &TeamAssignment) -> String {
    match end.outcome {
        Outcome::Draw => "DRAW".to_string(),
        Outcome::Winner(p) => {
            let distinct: std::collections::BTreeSet<u8> = teams.as_slice().iter().copied().collect();
            if distinct.len() < end.detail.len() {
                format!("TEAM {} WINS", teams.team_of(p))
            } else {
                format!("WINNER: SEAT {p}")
            }
        }
    }
}

/// 自己出局（多席位模式）：全屏失败/平局提示（不进入死后观战）。
pub fn draw_defeat_overlay(result: PlayerResultView) {
    let (sw, sh) = (screen_width(), screen_height());
    draw_rectangle(0.0, 0.0, sw, sh, Color::new(0.0, 0.0, 0.0, 0.62));
    draw_rectangle(sw / 2.0 - 320.0, sh / 2.0 - 110.0, 640.0, 220.0, Color::new(0.0, 0.0, 0.0, 0.9));
    let title = match result.verdict {
        VerdictView::Win => "VICTORY",
        VerdictView::Draw => "DRAW",
        VerdictView::Lose => "DEFEAT",
    };
    let reason = match result.reason {
        ReasonView::Rout => "rout",
        ReasonView::Timeout => "timeout",
        ReasonView::Resign => "resign",
        ReasonView::Disconnect => "disconnect",
    };
    draw_text(title, sw / 2.0 - 110.0, sh / 2.0 - 20.0, 60.0, Color::new(0.95, 0.85, 0.25, 1.0));
    draw_text(&format!("({reason})"), sw / 2.0 - 60.0, sh / 2.0 + 30.0, 24.0, GRAY);
    draw_text(
        "game over - press the window close button to exit",
        sw / 2.0 - 280.0,
        sh / 2.0 + 80.0,
        18.0,
        GRAY,
    );
}

#[cfg(test)]
mod tests {
    use super::visible_ground_bounds;
    use engine::MapData;

    #[test]
    fn visible_ground_bounds_keeps_x_and_y_ranges_independent() {
        let map = MapData {
            w: 96,
            h: 96,
            walk: vec![1; 96 * 96],
            build: vec![1; 96 * 96],
            ore: vec![0; 96 * 96],
            ore_regen_per_tick: 0,
            initial: Vec::new(),
        };
        // 故意用不同 x/y 范围；旧循环错误地用 x 范围迭代 y，
        // 会漏掉 y=37..59 这片矿/湖地物。
        assert_eq!(
            visible_ground_bounds((10.2, 35.4, 28.1, 58.2), &map),
            (8, 33, 31, 61)
        );
    }

    #[test]
    fn sprite_key_maps_defense_buildings() {
        let base = engine::ruleset::ItemDef {
            footprint: (1, 1),
            hp: 650,
            cost: 500,
            power: 0,
            can_deploy: false,
            produces_conyard: false,
            is_conyard: false,
            category: engine::ruleset::ItemCategory::Defense,
            produces: None,
            build_time: 1,
            speed: 0,
            weapon: Some(engine::ruleset::WeaponDef { damage: 14, range: 5, cooldown_ticks: 10 }),
            armor_permille: 1000,
            is_refinery: false,
            mine_ore: None,
            requires: None,
        };
        assert_eq!(super::sprite_key_for_icon(Some(&base)), Some("bunker"));
        let mut at = base.clone();
        at.weapon = Some(engine::ruleset::WeaponDef { damage: 60, range: 6, cooldown_ticks: 40 });
        assert_eq!(super::sprite_key_for_icon(Some(&at)), Some("anti_tank_turret"));
    }
}

//! 程序化等轴美术（Rust 版）：几何 → 面 → 屏幕。
//!
//! 与 `tools/art/*.py` 同源同参数（调色板 / 2:1 等轴 / 三阶光照 / 1px 描边），
//! 差别只是这里直接吐 [`Face`] 交给 macroquad 画。**没有二进制美术资产**：
//! 几何在编译期内建、阵营色运行时换，仓库里不存 PNG。
//!
//! # 语义契约
//!
//! - **纯渲染**：不读 [`engine::WorldState`]、不改协议状态；输入只有
//!   `Observation` 的实体（位置/血量/kind）+ 本地规则表（footprint/高度）。
//! - **深度排序**：实体按 `gx + gy + 占地` 升序（远 → 近），实体内部面按
//!   `x + y` 均值排序（画家算法）——等轴视角「近压远」全靠这一步。
//! - **确定性尺寸**：所有几何参数是常量（格子单位），同一 kind 每帧结果一致，
//!   不会有随机抖动。

use macroquad::prelude::*;

use protocol::{PlayerId, COORD_SCALE};

// ---- 常量 ---------------------------------------------------------------

/// 半格宽（像素基准）：1 格 = 64×32。
pub const HW: f32 = 32.0;
/// 半格高。
pub const HH: f32 = 16.0;
/// 1 格高度 = 多少像素（单位/建筑共用，略夸张便于辨识）。
pub const Z_SCALE: f32 = 64.0;
/// 描边色。
pub const OUTLINE: Color = Color::new(0.078, 0.09, 0.102, 1.0);
/// 固定光向（从摄像机一侧打来的左上前光）：等轴视角下可见的是 +x / +y 两个
/// 竖面，光必须带正分量，否则可见立面全部落在最暗档（旧值就是 [-0.5,-0.5]，
/// 导致建筑/单位整体发黑）。顶面最亮、+x 立面次之、+y 立面最暗，构成经典
/// 90 年代等轴精灵的三档立体感。
const LIGHT: [f32; 3] = [0.52, 0.30, 0.80];

// ---- 调色板（与 tools/art/palette.py 对应）-------------------------------

pub fn c(hex: u32) -> Color {
    let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
    let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
    let b = (hex & 0xFF) as f32 / 255.0;
    Color::new(r, g, b, 1.0)
}

pub const GRASS: [u32; 6] = [0x1a1c1a, 0x23271f, 0x2f3527, 0x3d4530, 0x4c5637, 0x5c6840];
pub const DIRT: [u32; 4] = [0x4a3b2a, 0x5c4a33, 0x6f5a3e, 0x836c4a];
pub const ROCK: [u32; 2] = [0x2b2f33, 0x3a4046];
pub const ORE: [u32; 3] = [0x8a6a1e, 0xb08a25, 0xd4ae3a];
pub const WATER: [u32; 3] = [0x1d3a4a, 0x2a5a70, 0x3d7d96];
/// 沙漠/沙地（暖色，低饱和）：平原与丘陵之间的干地。
pub const SAND: [u32; 4] = [0x6d5b3c, 0x7f6b46, 0x917c53, 0xa18d63];
/// 丘陵（更深、偏橄榄）：起伏地带。
pub const HILL: [u32; 4] = [0x1d2319, 0x262f20, 0x313c28, 0x3d4a31];
/// 地形渲染调色板（量化目标）：`terrain_color`/地物实际采样的地形色全集。
/// 顺序即 shader `palette[26]` 的顺序，**一次定死**（改动 = 换视觉口径）。
pub const TERRAIN_PALETTE: [u32; 26] = [
    GRASS[0], GRASS[1], GRASS[2], GRASS[3], GRASS[4], GRASS[5],
    SAND[0], SAND[1], SAND[2], SAND[3],
    HILL[0], HILL[1], HILL[2], HILL[3],
    DIRT[0], DIRT[1], DIRT[2], DIRT[3],
    ROCK[0], ROCK[1],
    WATER[0], WATER[1], WATER[2],
    ORE[0], ORE[1], ORE[2],
];
/// 墙体：暖砂 / 橄榄混凝土（RA1/2 的土黄厂房，不是冷灰）。
pub const WALL: [u32; 4] = [0x6a6350, 0x877e66, 0xa49a7d, 0xc1b596];
/// 屋顶：偏绿的深灰，压住墙体亮度、读出顶面。
pub const ROOF: [u32; 4] = [0x474a3e, 0x5f6353, 0x787d68, 0x939880];
/// 金属：冷钢色（履带、炮管、栏杆、塔架）。
pub const METAL: [u32; 4] = [0x4b5561, 0x66727f, 0x8493a2, 0xa6b4c2];
/// 混凝土：地坪、底座。
pub const CONCRETE: [u32; 4] = [0x5d5c53, 0x78776c, 0x929183, 0xadab9c];
/// 凹陷 / 阴影结构（窗洞、门缝、排气口）：比墙体暗但不再是死黑。
pub const DARK: [u32; 2] = [0x333a42, 0x47505a];
/// 高光金属（炮口、护栏顶、反光片）。
pub const BRIGHT: [u32; 3] = [0x9fabb8, 0xc8d2dc, 0xe6edf3];
/// 近黑（舱口、瞄具、轮胎缝）。
pub const BLACK: [u32; 2] = [0x23282d, 0x333a40];
/// 亮着的窗玻璃（暖黄，给厂房一点「有人」的生气）。
pub const GLASS: [u32; 3] = [0xd8a24e, 0xf0c06a, 0xffe0a0];
pub const UI_ACCENT: u32 = 0xe0bb46;

/// 阵营 ramp（暗/中/亮）——整体提亮，远看也认得出阵营。
pub const FACTION: [[u32; 3]; 8] = [
    [0x1f4d7a, 0x3d82c4, 0x7db9ec], // 蓝
    [0x7a2620, 0xc14b3c, 0xef8e78], // 红
    [0x25603a, 0x4ea463, 0x94d09a], // 绿
    [0x77621f, 0xc0a63e, 0xecd679], // 黄
    [0x1f5a60, 0x3fa9b0, 0x84d6db], // 青
    [0x4a2a66, 0x8a5bb5, 0xc49ae0], // 紫
    [0x6e3f14, 0xc07a34, 0xe8a863], // 橙
    [0x767e86, 0xb9c0c6, 0xe2e8ec], // 白
];

/// 材质：三阶色由调色板 + 光照档位选出。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mat {
    Wall,
    Roof,
    Metal,
    Concrete,
    Dark,
    Bright,
    Faction,
    Hazard,
    Glass,
    Black,
}

impl Mat {
    fn color(self, seat: PlayerId, level: usize) -> Color {
        let l = level.min(2);
        match self {
            Mat::Wall => c(WALL[[0, 2, 3][l]]),
            Mat::Roof => c(ROOF[[0, 2, 3][l]]),
            Mat::Metal => c(METAL[[0, 1, 3][l]]),
            Mat::Concrete => c(CONCRETE[[0, 1, 3][l]]),
            Mat::Dark => c(DARK[if l == 2 { 1 } else { 0 }]),
            Mat::Bright => c(BRIGHT[l]),
            Mat::Faction => c(FACTION[(seat as usize) % 8][l]),
            Mat::Hazard => c(UI_ACCENT),
            Mat::Glass => c(GLASS[l]),
            Mat::Black => c(BLACK[if l == 2 { 1 } else { 0 }]),
        }
    }
}

// ---- 几何 ---------------------------------------------------------------

/// 一个待绘制的凸面（顶点为格坐标，z 为格高度）。
#[derive(Clone, Debug)]
pub struct Face {
    pub verts: Vec<[f32; 3]>,
    pub normal: [f32; 3],
    pub mat: Mat,
}

/// 凸多边形棱柱集合（建筑/单位都由它拼）。
#[derive(Clone, Default, Debug)]
pub struct Mesh {
    pub faces: Vec<Face>,
}

type Poly = Vec<(f32, f32)>;

impl Mesh {
    pub fn new() -> Self {
        Self::default()
    }

    fn face(&mut self, verts: Vec<[f32; 3]>, normal: [f32; 3], mat: Mat) {
        self.faces.push(Face { verts, normal, mat });
    }

    /// 轴对齐盒体。
    pub fn add_box(&mut self, mn: [f32; 3], mx: [f32; 3], mat: Mat) {
        let poly = vec![(mn[0], mn[1]), (mx[0], mn[1]), (mx[0], mx[1]), (mn[0], mx[1])];
        self.add_prism(&poly, mn[2], mx[2], mat);
    }

    /// 凸多边形棱柱（CCW 轮廓）。
    pub fn add_prism(&mut self, poly: &[(f32, f32)], z0: f32, z1: f32, mat: Mat) {
        let n = poly.len();
        self.face(
            poly.iter().map(|(x, y)| [*x, *y, z1]).collect(),
            [0.0, 0.0, 1.0],
            mat,
        );
        self.face(
            poly.iter().map(|(x, y)| [*x, *y, z0]).collect(),
            [0.0, 0.0, -1.0],
            mat,
        );
        for i in 0..n {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % n];
            let (dx, dy) = (x1 - x0, y1 - y0);
            let len = (dx * dx + dy * dy).sqrt().max(1e-6);
            let normal = [dy / len, -dx / len, 0.0];
            self.face(
                vec![
                    [x0, y0, z0],
                    [x1, y1, z0],
                    [x1, y1, z1],
                    [x0, y0, z1],
                ],
                normal,
                mat,
            );
        }
    }
}

fn centroid(poly: &[(f32, f32)]) -> (f32, f32) {
    let n = poly.len() as f32;
    (
        poly.iter().map(|p| p.0).sum::<f32>() / n,
        poly.iter().map(|p| p.1).sum::<f32>() / n,
    )
}

fn shrink(poly: &[(f32, f32)], inset: f32) -> Poly {
    let (cx, cy) = centroid(poly);
    poly.iter()
        .map(|(x, y)| {
            let (dx, dy) = (cx - x, cy - y);
            let len = (dx * dx + dy * dy).sqrt().max(1e-6);
            (x + dx / len * inset, y + dy / len * inset)
        })
        .collect()
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Poly {
    vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

fn ngon(cx: f32, cy: f32, r: f32, n: usize) -> Poly {
    (0..n)
        .map(|i| {
            let a = std::f32::consts::TAU * i as f32 / n as f32;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

/// 底座 + 墙 + 45° 倒角 + 顶面。
fn beveled(m: &mut Mesh, poly: &[(f32, f32)], z0: f32, z1: f32, mat: Mat, inset: f32) {
    let inner = shrink(poly, inset);
    let zb = z1 - inset;
    m.add_prism(poly, z0, zb, mat);
    let n = poly.len();
    for i in 0..n {
        let (x0, y0) = poly[i];
        let (x1, y1) = poly[(i + 1) % n];
        let (ix0, iy0) = inner[i];
        let (ix1, iy1) = inner[(i + 1) % n];
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len = (dx * dx + dy * dy).sqrt().max(1e-6);
        let normal = [dy / len * 0.72, -dx / len * 0.72, 0.70];
        m.face(
            vec![
                [x0, y0, zb],
                [x1, y1, zb],
                [ix1, iy1, z1],
                [ix0, iy0, z1],
            ],
            normal,
            mat,
        );
    }
    m.face(inner.iter().map(|(x, y)| [*x, *y, z1]).collect(), [0.0, 0.0, 1.0], mat);
}

fn plinth(m: &mut Mesh, poly: &[(f32, f32)], h: f32, margin: f32) {
    let (cx, cy) = centroid(poly);
    let big: Poly = poly
        .iter()
        .map(|(x, y)| {
            let (dx, dy) = (x - cx, y - cy);
            let len = (dx * dx + dy * dy).sqrt().max(1e-6);
            (x + dx / len * margin, y + dy / len * margin)
        })
        .collect();
    m.add_prism(&big, 0.0, h, Mat::Concrete);
}

fn roof_slab(m: &mut Mesh, poly: &[(f32, f32)], z: f32, h: f32, inset: f32) -> Poly {
    let inner = shrink(poly, inset);
    m.add_prism(&inner, z, z + h, Mat::Roof);
    inner
}

fn railing(m: &mut Mesh, x0: f32, y0: f32, x1: f32, y1: f32, z: f32) {
    for (ax, ay, bx, by) in [(x0, y1, x1, y1), (x1, y0, x1, y1)] {
        let seg = ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt();
        let n = ((seg / 0.22) as i32).max(2);
        for i in 0..=n {
            let t = i as f32 / n as f32;
            let x = ax + (bx - ax) * t;
            let y = ay + (by - ay) * t;
            m.add_box([x - 0.012, y - 0.012, z], [x + 0.012, y + 0.012, z + 0.10], Mat::Metal);
        }
        m.add_box(
            [ax.min(bx), ay.min(by) - 0.014, z + 0.09],
            [ax.max(bx) + 0.014, ay.max(by) + 0.014, z + 0.115],
            Mat::Metal,
        );
    }
}

fn dish(m: &mut Mesh, x: f32, y: f32, z: f32) {
    m.add_box([x - 0.02, y - 0.02, z], [x + 0.02, y + 0.02, z + 0.20], Mat::Dark);
    m.add_prism(&ngon(x, y, 0.11, 8), z + 0.20, z + 0.24, Mat::Metal);
    m.add_prism(&ngon(x, y, 0.075, 8), z + 0.24, z + 0.28, Mat::Bright);
}

fn vent(m: &mut Mesh, x: f32, y: f32, z: f32, w: f32) {
    m.add_box([x, y, z], [x + w, y + w, z + 0.06], Mat::Metal);
    m.add_box([x + 0.03, y + 0.03, z + 0.06], [x + w - 0.03, y + w - 0.03, z + 0.09], Mat::Black);
}

fn window_row(m: &mut Mesh, x0: f32, x1: f32, y: f32, z: f32, n: usize, w: f32) {
    let gap = (x1 - x0) / n as f32;
    for i in 0..n {
        let wx = x0 + i as f32 * gap + gap * 0.20;
        m.add_box([wx, y, z - 0.075], [wx + w + 0.035, y + 0.02, z + 0.075], Mat::Dark);
        // 亮着灯的窗格（暖黄）+ 上沿高光，夜里/暗色地图上也能读出立面。
        m.add_box([wx + 0.018, y + 0.02, z - 0.055], [wx + w + 0.017, y + 0.030, z + 0.055], Mat::Glass);
        m.add_box([wx + 0.018, y + 0.02, z + 0.030], [wx + w + 0.017, y + 0.035, z + 0.055], Mat::Bright);
    }
}

/// 沿 **+x 立面**（等轴视角的右侧墙）排一列亮窗；参数意义同 [`window_row`]。
fn window_row_x(m: &mut Mesh, x: f32, y0: f32, y1: f32, z: f32, n: usize, w: f32) {
    let gap = (y1 - y0) / n as f32;
    for i in 0..n {
        let wy = y0 + i as f32 * gap + gap * 0.20;
        m.add_box([x, wy, z - 0.075], [x + 0.02, wy + w + 0.035, z + 0.075], Mat::Dark);
        m.add_box([x + 0.02, wy + 0.018, z - 0.055], [x + 0.035, wy + w + 0.017, z + 0.055], Mat::Glass);
        m.add_box([x + 0.02, wy + 0.018, z + 0.030], [x + 0.035, wy + w + 0.017, z + 0.055], Mat::Bright);
    }
}

/// 四角壁柱：让厂房不再是「一个光板盒子」，转角有结构感。
fn corner_columns(m: &mut Mesh, base: &[(f32, f32)], z0: f32, z1: f32) {
    let (cx, cy) = centroid(base);
    for (x, y) in base {
        let dx = (x - cx).signum();
        let dy = (y - cy).signum();
        let (px, py) = (x + dx * 0.02, y + dy * 0.02);
        m.add_box(
            [px - 0.055, py - 0.055, z0],
            [px + 0.055, py + 0.055, z1],
            Mat::Metal,
        );
    }
}

fn id_plate(m: &mut Mesh, x: f32, y: f32, z: f32) {
    m.add_box([x, y, z], [x + 0.26, y + 0.02, z + 0.10], Mat::Bright);
    for i in 0..3 {
        m.add_box(
            [x + 0.04 + i as f32 * 0.07, y + 0.02, z + 0.035],
            [x + 0.072 + i as f32 * 0.07, y + 0.03, z + 0.075],
            Mat::Black,
        );
    }
}

/// 沿墙面走的亮色管道（转角处有接头块）。
fn pipe(m: &mut Mesh, pts: &[(f32, f32)], z: f32, r: f32) {
    for w in pts.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        m.add_box(
            [x0.min(x1) - r, y0.min(y1) - r, z - r],
            [x0.max(x1) + r, y0.max(y1) + r, z + r],
            Mat::Bright,
        );
    }
    for &(x, y) in pts {
        m.add_box(
            [x - r * 1.3, y - r * 1.3, z - r * 1.3],
            [x + r * 1.3, y + r * 1.3, z + r * 1.3],
            Mat::Metal,
        );
    }
}

/// 墙上的检修爬梯（两根立杆 + 横档）。
fn ladder(m: &mut Mesh, x: f32, y: f32, z0: f32, z1: f32) {
    m.add_box([x, y, z0], [x + 0.028, y + 0.11, z1], Mat::Metal);
    m.add_box([x + 0.085, y, z0], [x + 0.113, y + 0.11, z1], Mat::Metal);
    let mut z = z0 + 0.04;
    while z < z1 - 0.02 {
        m.add_box([x, y + 0.02, z], [x + 0.113, y + 0.09, z + 0.014], Mat::Bright);
        z += 0.07;
    }
}

/// 板缝铆钉：沿基座轮廓一圈小亮钉，给大面墙一点颗粒感。
fn rivets(m: &mut Mesh, poly: &[(f32, f32)], z: f32) {
    let n = poly.len();
    for i in 0..n {
        let (x0, y0) = poly[i];
        let (x1, y1) = poly[(i + 1) % n];
        let seg = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        let k = ((seg / 0.30) as usize).max(2);
        for j in 0..k {
            let t = (j as f32 + 0.5) / k as f32;
            let x = x0 + (x1 - x0) * t;
            let y = y0 + (y1 - y0) * t;
            m.add_box(
                [x - 0.016, y - 0.016, z],
                [x + 0.016, y + 0.016, z + 0.018],
                Mat::Bright,
            );
        }
    }
}

fn door_frame(m: &mut Mesh, x0: f32, x1: f32, y: f32, z0: f32, z1: f32) {
    m.add_box([x0 - 0.04, y, z0], [x0, y + 0.04, z1 + 0.05], Mat::Metal);
    m.add_box([x1, y, z0], [x1 + 0.04, y + 0.04, z1 + 0.05], Mat::Metal);
    m.add_box([x0 - 0.04, y, z1], [x1 + 0.04, y + 0.04, z1 + 0.05], Mat::Metal);
}

fn hazard(m: &mut Mesh, x0: f32, y0: f32, x1: f32, y1: f32, z0: f32, z1: f32, steps: usize) {
    let dx = (x1 - x0) / steps as f32;
    for i in 0..steps {
        let mat = if i % 2 == 0 { Mat::Hazard } else { Mat::Black };
        m.add_box([x0 + i as f32 * dx, y0, z0], [x0 + (i + 1) as f32 * dx, y1, z1], mat);
    }
}

fn trim_band(m: &mut Mesh, poly: &[(f32, f32)], z: f32, h: f32, inset: f32) {
    m.add_prism(&shrink(poly, inset), z, z + h, Mat::Faction);
}

// ---- 建筑（与 tools/art/scene.py 同参数）-------------------------------

pub fn conyard() -> Mesh {
    let mut m = Mesh::new();
    let base = rect(0.25, 0.25, 2.75, 2.75);
    plinth(&mut m, &base, 0.055, 0.08);
    beveled(&mut m, &base, 0.055, 0.60, Mat::Wall, 0.07);
    trim_band(&mut m, &base, 0.555, 0.045, 0.015);
    let slab = roof_slab(&mut m, &base, 0.60, 0.05, 0.06);
    let (rx0, ry0) = slab[3];
    let (rx1, ry1) = slab[2];
    railing(&mut m, rx0, ry0, rx1, ry1, 0.65);
    corner_columns(&mut m, &base, 0.06, 0.55);
    let l2 = rect(0.75, 0.75, 2.25, 2.25);
    beveled(&mut m, &l2, 0.65, 0.95, Mat::Wall, 0.045);
    trim_band(&mut m, &l2, 0.905, 0.035, 0.015);
    m.add_prism(&rect(1.05, 1.05, 1.95, 1.70), 0.95, 0.99, Mat::Roof);
    m.add_box([1.2, 1.2, 0.99], [1.8, 1.6, 1.0], Mat::Black);
    // 吊车
    m.add_box([0.55, 1.15, 0.95], [0.70, 1.30, 1.58], Mat::Metal);
    m.add_box([0.55, 1.18, 1.52], [2.35, 1.28, 1.60], Mat::Metal);
    m.add_box([1.88, 1.16, 1.40], [2.08, 1.30, 1.52], Mat::Dark);
    m.add_box([1.96, 1.21, 1.22], [2.00, 1.25, 1.40], Mat::Dark);
    // 天线 / 卫星锅 / 旗
    m.add_box([2.45, 2.45, 0.65], [2.52, 2.52, 1.55], Mat::Dark);
    m.add_box([2.45, 2.45, 1.40], [2.95, 2.52, 1.55], Mat::Faction);
    dish(&mut m, 1.35, 1.55, 0.99);
    // 门/窗/编号
    m.add_box([0.95, 2.74, 0.055], [1.75, 2.79, 0.40], Mat::Dark);
    door_frame(&mut m, 0.95, 1.75, 2.74, 0.055, 0.42);
    hazard(&mut m, 0.95, 2.79, 1.75, 2.84, 0.42, 0.50, 8);
    window_row(&mut m, 0.40, 0.90, 2.79, 0.34, 2, 0.14);
    window_row(&mut m, 1.85, 2.50, 2.79, 0.34, 2, 0.16);
    window_row_x(&mut m, 2.79, 0.42, 2.28, 0.34, 3, 0.18);
    id_plate(&mut m, 0.35, 2.79, 0.20);
    pipe(&mut m, &[(2.79, 0.55), (2.79, 1.35), (2.40, 1.75)], 0.50, 0.032);
    ladder(&mut m, 0.30, 1.85, 0.055, 0.60);
    rivets(&mut m, &base, 0.585);
    m
}

pub fn power_plant() -> Mesh {
    let mut m = Mesh::new();
    let base = rect(0.2, 0.2, 1.8, 1.8);
    plinth(&mut m, &base, 0.055, 0.08);
    beveled(&mut m, &base, 0.055, 0.42, Mat::Wall, 0.07);
    trim_band(&mut m, &base, 0.375, 0.045, 0.015);
    let slab = roof_slab(&mut m, &base, 0.42, 0.045, 0.06);
    railing(&mut m, slab[3].0, slab[3].1, slab[2].0, slab[2].1, 0.465);
    vent(&mut m, 0.45, 1.15, 0.465, 0.24);
    vent(&mut m, 1.05, 1.15, 0.465, 0.24);
    for cy in [0.60, 1.28] {
        m.add_prism(&ngon(0.62, cy, 0.20, 8), 0.42, 0.50, Mat::Dark);
        m.add_prism(&ngon(0.62, cy, 0.145, 8), 0.50, 1.12, Mat::Metal);
        m.add_prism(&ngon(0.62, cy, 0.155, 8), 1.09, 1.16, Mat::Hazard);
        m.add_prism(&ngon(0.62, cy, 0.10, 8), 1.16, 1.19, Mat::Black);
    }
    m.add_box([1.22, 1.18, 0.42], [1.70, 1.68, 0.64], Mat::Dark);
    for i in 0..4 {
        m.add_box(
            [1.25 + i as f32 * 0.11, 1.18, 0.64],
            [1.31 + i as f32 * 0.11, 1.68, 0.70],
            Mat::Metal,
        );
    }
    window_row(&mut m, 0.30, 1.00, 1.79, 0.28, 2, 0.20);
    window_row_x(&mut m, 1.84, 0.30, 0.95, 0.28, 2, 0.20);
    hazard(&mut m, 1.30, 1.79, 1.74, 1.84, 0.10, 0.18, 4);
    pipe(&mut m, &[(0.20, 1.72), (1.15, 1.72)], 0.30, 0.032);
    id_plate(&mut m, 0.28, 1.79, 0.14);
    rivets(&mut m, &base, 0.405);
    m
}

pub fn refinery() -> Mesh {
    let mut m = Mesh::new();
    let base = rect(0.2, 0.2, 2.8, 1.8);
    plinth(&mut m, &base, 0.055, 0.08);
    beveled(&mut m, &base, 0.055, 0.48, Mat::Wall, 0.07);
    trim_band(&mut m, &base, 0.435, 0.045, 0.015);
    corner_columns(&mut m, &base, 0.06, 0.44);
    let slab = roof_slab(&mut m, &base, 0.48, 0.05, 0.06);
    railing(&mut m, slab[3].0, slab[3].1, slab[2].0, slab[2].1, 0.525);
    for cx in [0.85, 1.72] {
        m.add_prism(&ngon(cx, 1.0, 0.32, 10), 0.48, 0.54, Mat::Dark);
        m.add_prism(&ngon(cx, 1.0, 0.27, 10), 0.54, 1.12, Mat::Metal);
        for z in [0.70, 0.88, 1.06] {
            m.add_prism(&ngon(cx, 1.0, 0.285, 10), z, z + 0.03, Mat::Bright);
        }
        m.add_prism(&ngon(cx, 1.0, 0.24, 10), 1.12, 1.17, Mat::Faction);
    }
    m.add_box([2.10, 0.32, 0.48], [2.62, 0.82, 0.76], Mat::Metal);
    vent(&mut m, 2.20, 0.42, 0.76, 0.18);
    m.add_box([2.02, 1.32, 0.055], [2.62, 1.70, 0.32], Mat::Dark);
    door_frame(&mut m, 2.02, 2.62, 1.70, 0.055, 0.32);
    hazard(&mut m, 2.02, 1.70, 2.62, 1.76, 0.32, 0.40, 6);
    window_row(&mut m, 0.35, 1.50, 1.79, 0.26, 3, 0.20);
    window_row_x(&mut m, 2.84, 0.30, 1.22, 0.26, 2, 0.22);
    id_plate(&mut m, 0.26, 1.79, 0.12);
    ladder(&mut m, 0.26, 0.50, 0.055, 0.48);
    rivets(&mut m, &base, 0.465);
    pipe(&mut m, &[(1.12, 1.0), (1.45, 1.0)], 0.94, 0.032);
    pipe(&mut m, &[(1.72, 1.27), (1.72, 1.60), (2.15, 1.60)], 0.84, 0.032);
    m
}

pub fn barracks() -> Mesh {
    let mut m = Mesh::new();
    let base = rect(0.2, 0.2, 1.8, 1.75);
    plinth(&mut m, &base, 0.055, 0.08);
    beveled(&mut m, &base, 0.055, 0.50, Mat::Wall, 0.07);
    trim_band(&mut m, &base, 0.455, 0.045, 0.015);
    roof_slab(&mut m, &base, 0.50, 0.045, 0.06);
    vent(&mut m, 0.42, 0.85, 0.54, 0.20);
    vent(&mut m, 0.95, 0.85, 0.54, 0.20);
    dish(&mut m, 1.45, 0.75, 0.54);
    window_row(&mut m, 0.42, 1.30, 1.74, 0.28, 3, 0.16);
    window_row_x(&mut m, 1.84, 0.35, 1.15, 0.28, 2, 0.18);
    m.add_box([0.70, 1.70, 0.055], [1.32, 1.75, 0.38], Mat::Metal);
    for i in 0..5 {
        m.add_box(
            [0.72, 1.75, 0.07 + i as f32 * 0.058],
            [1.30, 1.78, 0.10 + i as f32 * 0.058],
            Mat::Dark,
        );
    }
    door_frame(&mut m, 0.70, 1.32, 1.70, 0.055, 0.38);
    hazard(&mut m, 0.66, 1.78, 1.36, 1.83, 0.42, 0.48, 6);
    m.add_box([1.58, 0.32, 0.50], [1.64, 0.38, 1.05], Mat::Dark);
    m.add_box([1.63, 0.33, 0.95], [1.98, 0.38, 1.07], Mat::Faction);
    id_plate(&mut m, 0.26, 1.74, 0.30);
    rivets(&mut m, &base, 0.485);
    m
}

pub fn war_factory() -> Mesh {
    let mut m = Mesh::new();
    let base = rect(0.25, 0.25, 2.75, 2.75);
    plinth(&mut m, &base, 0.055, 0.08);
    beveled(&mut m, &base, 0.055, 0.76, Mat::Wall, 0.08);
    trim_band(&mut m, &base, 0.715, 0.045, 0.015);
    roof_slab(&mut m, &base, 0.76, 0.04, 0.09);
    for i in 0..3 {
        m.add_box(
            [0.60 + i as f32 * 0.62, 1.15, 0.80],
            [1.05 + i as f32 * 0.62, 1.50, 0.87],
            Mat::Black,
        );
    }
    vent(&mut m, 1.85, 0.55, 0.80, 0.28);
    vent(&mut m, 2.20, 0.55, 0.80, 0.28);
    m.add_box([0.45, 1.95, 0.80], [2.55, 2.03, 0.86], Mat::Metal);
    railing(&mut m, 0.40, 2.45, 2.60, 2.45, 0.80);
    dish(&mut m, 0.65, 0.55, 0.80);
    // 大门
    m.add_box([0.62, 2.70, 0.055], [2.38, 2.77, 0.54], Mat::Metal);
    for i in 0..8 {
        let z = 0.07 + i as f32 * 0.058;
        let mat = if i % 2 == 0 { Mat::Metal } else { Mat::Dark };
        m.add_box([0.66, 2.77, z], [2.34, 2.81, z + 0.036], mat);
    }
    door_frame(&mut m, 0.62, 2.38, 2.70, 0.055, 0.54);
    hazard(&mut m, 0.62, 2.81, 2.38, 2.86, 0.58, 0.66, 10);
    m.add_box([1.35, 2.79, 0.68], [1.65, 2.83, 0.74], Mat::Hazard);
    m.add_box([2.70, 1.15, 0.055], [2.76, 1.55, 0.34], Mat::Dark);
    door_frame(&mut m, 2.70, 2.76, 1.15, 0.055, 0.34);
    m.add_prism(&ngon(2.45, 2.45, 0.10, 8), 0.76, 1.02, Mat::Metal);
    m.add_prism(&ngon(2.45, 2.45, 0.11, 8), 1.00, 1.04, Mat::Hazard);
    window_row(&mut m, 0.45, 2.55, 2.71, 0.30, 5, 0.18);
    window_row_x(&mut m, 2.79, 0.40, 1.02, 0.30, 2, 0.20);
    window_row_x(&mut m, 2.79, 1.72, 2.48, 0.30, 2, 0.20);
    pipe(&mut m, &[(2.70, 0.50), (2.70, 1.00), (2.35, 1.00)], 0.48, 0.032);
    ladder(&mut m, 0.30, 1.55, 0.055, 0.76);
    id_plate(&mut m, 0.32, 2.71, 0.62);
    rivets(&mut m, &base, 0.740);
    m
}

// ---- 单位 ---------------------------------------------------------------

const TANK_HULL: [(f32, f32); 8] = [
    (0.05, -0.26),
    (0.76, -0.26),
    (0.93, -0.15),
    (0.93, 0.15),
    (0.76, 0.26),
    (0.05, 0.26),
    (0.02, 0.15),
    (0.02, -0.15),
];
const TURRET: [(f32, f32); 6] = [
    (0.31, -0.15),
    (0.56, -0.17),
    (0.63, -0.08),
    (0.63, 0.08),
    (0.56, 0.17),
    (0.31, 0.15),
];

/// 8 方向下标 → 旋转角（度）。`frame` 为行进相位。
pub fn tank(frame: u8) -> Mesh {
    let mut m = Mesh::new();
    for sy in [-0.32f32, 0.20] {
        m.add_box([0.02, sy, 0.0], [0.95, sy + 0.12, 0.15], Mat::Dark);
        m.add_box([0.03, sy, 0.13], [0.94, sy + 0.12, 0.17], Mat::Bright);
        for i in 0..6 {
            if (i + frame as usize) % 2 == 0 {
                let bx = 0.05 + i as f32 * 0.15 + 0.02 * (frame % 4) as f32;
                m.add_box([bx, sy - 0.005, 0.02], [bx + 0.07, sy + 0.125, 0.14], Mat::Metal);
            }
        }
    }
    m.add_prism(&TANK_HULL, 0.14, 0.30, Mat::Faction);
    m.add_prism(&[(0.78, -0.10), (0.92, 0.0), (0.78, 0.10)], 0.14, 0.26, Mat::Faction);
    m.add_prism(&TURRET, 0.30, 0.47, Mat::Faction);
    m.add_box([0.40, -0.06, 0.47], [0.50, 0.06, 0.52], Mat::Dark);
    m.add_box([0.60, -0.04, 0.35], [0.72, 0.04, 0.42], Mat::Metal);
    m.add_box([0.70, -0.028, 0.37], [1.32, 0.028, 0.41], Mat::Bright);
    m.add_box([1.26, -0.05, 0.355], [1.34, 0.05, 0.425], Mat::Metal);
    m.add_box([0.33, 0.11, 0.47], [0.36, 0.14, 0.86], Mat::Dark);
    // 车头灯（两只）+ 尾舱杂物箱 + 炮塔顶舱盖：小尺寸但把车从「盒子」读成载具。
    m.add_box([0.865, -0.17, 0.17], [0.925, -0.07, 0.23], Mat::Bright);
    m.add_box([0.865, 0.07, 0.17], [0.925, 0.17, 0.23], Mat::Bright);
    m.add_box([0.04, -0.12, 0.30], [0.16, 0.12, 0.37], Mat::Metal);
    m.add_box([0.37, -0.05, 0.47], [0.45, 0.05, 0.50], Mat::Metal);
    m
}

pub fn harvester(frame: u8) -> Mesh {
    let mut m = Mesh::new();
    for sy in [-0.32f32, 0.20] {
        m.add_box([0.02, sy, 0.0], [0.95, sy + 0.12, 0.15], Mat::Dark);
        m.add_box([0.03, sy, 0.13], [0.94, sy + 0.12, 0.17], Mat::Bright);
        for i in 0..6 {
            if (i + frame as usize) % 2 == 0 {
                let bx = 0.05 + i as f32 * 0.15 + 0.02 * (frame % 4) as f32;
                m.add_box([bx, sy - 0.005, 0.02], [bx + 0.07, sy + 0.125, 0.14], Mat::Metal);
            }
        }
    }
    m.add_prism(&rect(0.05, -0.25, 0.34, 0.25), 0.14, 0.44, Mat::Faction);
    m.add_box([0.10, -0.16, 0.44], [0.28, 0.02, 0.50], Mat::Dark);
    m.add_prism(&rect(0.34, -0.26, 0.95, 0.26), 0.14, 0.46, Mat::Metal);
    m.add_prism(&rect(0.38, -0.22, 0.92, 0.22), 0.46, 0.64, Mat::Hazard);
    // 驾驶室前窗（暖玻璃）+ 货斗上沿亮条
    m.add_box([0.335, -0.17, 0.29], [0.35, 0.07, 0.40], Mat::Glass);
    m.add_box([0.38, -0.225, 0.63], [0.92, 0.225, 0.66], Mat::Bright);
    m
}

/// 步兵：小方块人（头盔 + 躯干 + 枪）。`frame` 为行走相位。
pub fn infantry(frame: u8) -> Mesh {
    let mut m = Mesh::new();
    let bob = if frame % 2 == 0 { 0.0 } else { 0.01 };
    m.add_prism(&ngon(0.5, 0.5, 0.11, 6), 0.0, 0.16, Mat::Dark);
    m.add_prism(&rect(0.42, 0.42, 0.58, 0.58), 0.14 + bob, 0.34 + bob, Mat::Faction);
    m.add_box([0.44, 0.44, 0.34 + bob], [0.56, 0.56, 0.42 + bob], Mat::Metal);
    m.add_box([0.455, 0.455, 0.42 + bob], [0.545, 0.545, 0.445 + bob], Mat::Bright);
    m.add_box([0.40, 0.46, 0.20 + bob], [0.42, 0.54, 0.34 + bob], Mat::Metal);
    m.add_box([0.56, 0.48, 0.30 + bob], [0.80, 0.52, 0.335 + bob], Mat::Bright);
    m
}

/// 按 kind 取建筑几何（未知 kind → 小方块，避免 panic）。
pub fn building_for(kind: u32, rules: &engine::ruleset::Ruleset) -> Mesh {
    let name_hint = rules.items.get(&kind);
    let is_conyard = name_hint.map(|d| d.is_conyard).unwrap_or(false);
    let is_refinery = name_hint.map(|d| d.is_refinery).unwrap_or(false);
    let produces = name_hint.and_then(|d| d.produces);
    if is_conyard {
        conyard()
    } else if is_refinery {
        refinery()
    } else if produces == Some(engine::ruleset::ItemCategory::Infantry) {
        barracks()
    } else if produces == Some(engine::ruleset::ItemCategory::Vehicle) {
        war_factory()
    } else if name_hint.map(|d| d.power > 0).unwrap_or(false) {
        power_plant()
    } else {
        let mut m = Mesh::new();
        m.add_box([0.1, 0.1, 0.0], [0.9, 0.9, 0.5], Mat::Wall);
        m
    }
}

// ---- 绘制 ---------------------------------------------------------------

/// 等轴相机（格中心 + 缩放）。
#[derive(Clone, Copy, Debug)]
pub struct IsoCam {
    pub cx: f32,
    pub cy: f32,
    /// 像素 / 格（1 格宽 = zoom 像素）。
    pub zoom: f32,
    /// 额外屏幕偏移（图标渲染定位于面板格内）。
    pub off: (f32, f32),
}

impl IsoCam {
    /// 格坐标 → 屏幕像素（z 为格高度，向上为负 y）。
    pub fn project(&self, screen: (f32, f32), gx: f32, gy: f32, z: f32) -> (f32, f32) {
        let k = self.zoom / 64.0;
        let dx = (gx - gy) - (self.cx - self.cy);
        let dy = (gx + gy) - (self.cx + self.cy);
        (
            screen.0 / 2.0 + self.off.0 + dx * HW * k,
            screen.1 / 2.0 + self.off.1 + dy * HH * k - z * Z_SCALE * k,
        )
    }

    /// 屏幕像素 → 格坐标（浮点，z=0 平面）。
    pub fn unproject(&self, screen: (f32, f32), px: f32, py: f32) -> (f32, f32) {
        let k = self.zoom / 64.0;
        let u = (px - screen.0 / 2.0 - self.off.0) / (HW * k) + (self.cx - self.cy);
        let v = (py - screen.1 / 2.0 - self.off.1) / (HH * k) + (self.cx + self.cy);
        ((u + v) / 2.0, (v - u) / 2.0)
    }

    /// 平移（屏幕像素位移 → 格位移，沿等轴）。
    pub fn pan_px(&mut self, dx: f32, dy: f32) {
        let k = self.zoom / 64.0;
        let u = dx / (HW * k);
        let v = dy / (HH * k);
        self.cx += (u + v) / 2.0;
        self.cy += (v - u) / 2.0;
    }
}

/// 面向相机排序用的深度键（越大越近）。
pub fn depth_key(gx: f32, gy: f32, fw: f32, fh: f32) -> f32 {
    gx + gy + fw + fh
}

fn level(normal: [f32; 3]) -> usize {
    let lam = normal[0] * LIGHT[0] + normal[1] * LIGHT[1] + normal[2] * LIGHT[2];
    if lam > 0.62 {
        2
    } else if lam > 0.34 {
        1
    } else {
        0
    }
}

/// 程序化模型缓存 id（与条目 kind 区分；条目 kind 是小整数，直接用于建筑）。
pub const MODEL_HARVESTER: u32 = 0x0100_0000;
pub const MODEL_INFANTRY: u32 = 0x0100_0001;
pub const MODEL_TANK: u32 = 0x0100_0002;

thread_local! {
    /// PF12：已构建且已按深度排好序的面列表缓存。
    /// key = (模型 id, yaw8, 阵营色)。
    static FACE_CACHE: std::cell::RefCell<
        std::collections::BTreeMap<(u32, u8, u8), Vec<Face>>,
    > = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

fn face_depth(f: &Face) -> f32 {
    f.verts.iter().map(|v| v[0] + v[1]).sum::<f32>()
}

/// 画一个程序化模型：首次遇到 `(model_id, yaw8, seat)` 时构建网格并排好面，
/// 之后直接复用已排序面列表（PF12）。`yaw8` = 8 方向下标（0..7）。
#[allow(clippy::too_many_arguments)]
pub fn draw_model<F: FnOnce() -> Mesh>(
    cam: &IsoCam,
    screen: (f32, f32),
    model_id: u32,
    build: F,
    origin: (f32, f32),
    seat: PlayerId,
    tint: f32,
    yaw8: u8,
) {
    let key = (model_id, yaw8 % 8, seat);
    FACE_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if !map.contains_key(&key) {
            let mut mesh = build();
            // 稳定排序：与旧 draw_mesh 先拆 order 再稳定排序的并列顺序一致。
            mesh.faces.sort_by(|a, b| {
                face_depth(a)
                    .partial_cmp(&face_depth(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            map.insert(key, mesh.faces);
        }
        let faces = map.get(&key).expect("inserted above");
        draw_faces(cam, screen, faces, origin, seat, tint, yaw8 as f32 * std::f32::consts::FRAC_PI_4);
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_faces(
    cam: &IsoCam,
    screen: (f32, f32),
    faces: &[Face],
    origin: (f32, f32),
    seat: PlayerId,
    tint: f32,
    yaw: f32,
) {
    let (sn, cs) = yaw.sin_cos();
    // 复用同一缓冲区，去掉每面 `Vec` 分配。
    let mut pts: Vec<(f32, f32)> = Vec::with_capacity(8);
    for f in faces {
        let mut col = f.mat.color(seat, level(f.normal));
        col.r *= tint;
        col.g *= tint;
        col.b *= tint;
        pts.clear();
        for v in &f.verts {
            let (dx, dy) = (v[0] - 0.5, v[1] - 0.5);
            let rx = dx * cs - dy * sn + 0.5;
            let ry = dx * sn + dy * cs + 0.5;
            pts.push(cam.project(screen, origin.0 + rx, origin.1 + ry, v[2]));
        }
        for i in 1..pts.len().saturating_sub(1) {
            draw_triangle(
                Vec2::new(pts[0].0, pts[0].1),
                Vec2::new(pts[i].0, pts[i].1),
                Vec2::new(pts[i + 1].0, pts[i + 1].1),
                col,
            );
        }
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            draw_line(a.0, a.1, b.0, b.1, 1.0, OUTLINE);
        }
    }
}

/// 画一个网格（自动面排序 + 描边）。`clip_z` 用于「在建」高度遮罩。
#[allow(dead_code)]
pub fn draw_mesh(
    cam: &IsoCam,
    screen: (f32, f32),
    mesh: &Mesh,
    origin: (f32, f32),
    seat: PlayerId,
    tint: f32,
    clip_z: Option<f32>,
    yaw: f32,
) {
    let mut order: Vec<usize> = (0..mesh.faces.len()).collect();
    order.sort_by(|&a, &b| {
        let da = mesh.faces[a].verts.iter().map(|v| v[0] + v[1]).sum::<f32>();
        let db = mesh.faces[b].verts.iter().map(|v| v[0] + v[1]).sum::<f32>();
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    });
    for idx in order {
        let f = &mesh.faces[idx];
        if let Some(z) = clip_z {
            if f.verts.iter().any(|v| v[2] > z + 1e-4) {
                continue;
            }
        }
        let mut col = f.mat.color(seat, level(f.normal));
        col.r *= tint;
        col.g *= tint;
        col.b *= tint;
        let (sn, cs) = yaw.sin_cos();
        let pts: Vec<(f32, f32)> = f
            .verts
            .iter()
            .map(|v| {
                // 绕单位中心 (0.5,0.5) 旋转
                let (dx, dy) = (v[0] - 0.5, v[1] - 0.5);
                let rx = dx * cs - dy * sn + 0.5;
                let ry = dx * sn + dy * cs + 0.5;
                cam.project(screen, origin.0 + rx, origin.1 + ry, v[2])
            })
            .collect();
        // 凸多边形 → 三角扇
        for i in 1..pts.len().saturating_sub(1) {
            draw_triangle(
                Vec2::new(pts[0].0, pts[0].1),
                Vec2::new(pts[i].0, pts[i].1),
                Vec2::new(pts[i + 1].0, pts[i + 1].1),
                col,
            );
        }
        // 1px 描边（首尾闭合）
        for i in 0..pts.len() {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            draw_line(a.0, a.1, b.0, b.1, 1.0, OUTLINE);
        }
    }
}

/// 格坐标（Q10 定点）→ 浮点格。
pub fn fixed_to_grid(v: i64) -> f32 {
    v as f32 / COORD_SCALE as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn terrain_palette_is_complete_and_unique() {
        assert_eq!(TERRAIN_PALETTE.len(), 26);
        let uniq: BTreeSet<u32> = TERRAIN_PALETTE.iter().copied().collect();
        assert_eq!(uniq.len(), 26, "调色板有重复色");
    }
}

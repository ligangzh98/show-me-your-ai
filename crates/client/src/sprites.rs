//! 离线烘焙精灵（Blender 方案 B）。
//!
//! 建筑与坦克由 Blender 离线渲染 → 量化 → 描边（见 `tools/art/make_sprites.py`），
//! 客户端只负责按**游戏投影**贴图：
//!
//! - 换算基准：精灵是在 `zoom = 64`（1 格 = 64×32 px）下量出来的，
//!   运行时按 `zoom / 64` 等比缩放；
//! - 锚点：渲染相机对准模型原点（脚底中心），所以精灵的「原点」就是
//!   实体占地中心对应的地面点 —— 直接锚在 `IsoCam::project(中心, z=0)`；
//! - 方向：8 向与 `input::Facings` 的 0..7 一一对应（渲染时已做水平镜像，
//!   与 [`crate::art::IsoCam`] 的 +x/+y 屏幕方向一致）；
//! - 阵营：8 套离线烘焙（蓝红绿黄青紫橙白），运行时不染色。
//!
//! **资产缺失 → 返回 `None`**，渲染层自动退回程序化几何（[`crate::art`]）。
//! 资产目录默认 `<repo>/assets/sprites`，可用环境变量 `SHOWME_ART_DIR` 覆盖。

use macroquad::prelude::*;
use std::path::{Path, PathBuf};

use crate::sprites_meta::{PLANT_ORIGIN, PLANT_SIZE, TANK_CELL, TANK_ORIGIN};

/// 阵营套数（与 `art::FACTION` 一致）。
pub const FACTIONS: usize = 8;
/// 方向数。
pub const DIRS: usize = 8;
/// 车体动画帧数。
pub const FRAMES: usize = 4;
/// 坦克图集：8 列（方向）× 5 行（车体帧 0..3 + 炮塔）。
const TANK_COLS: usize = 8;
const TANK_TURRET_ROW: usize = 4;

/// 已加载的精灵集。
pub struct Sprites {
    /// 电厂：每阵营一张（整图即一格）。
    plant: Vec<Texture2D>,
    /// 坦克图集：每阵营一张（8 列 × 5 行）。
    tank: Vec<Texture2D>,
}

impl Sprites {
    /// 从磁盘加载；任何一个文件缺失/损坏都返回 `None`（整体退回程序化美术）。
    pub fn load() -> Option<Self> {
        let dir = art_dir();
        let mut plant = Vec::with_capacity(FACTIONS);
        let mut tank = Vec::with_capacity(FACTIONS);
        for i in 0..FACTIONS {
            plant.push(load_texture(
                &dir.join("power_plant").join(format!("f{i}.png")),
            )?);
            tank.push(load_texture(&dir.join("tank").join(format!("f{i}.png")))?);
        }
        Some(Self { plant, tank })
    }

    /// 电厂：`ax/ay` = 脚底中心的地面投影点，`k` = zoom/64。
    pub fn draw_plant(&self, seat: u8, ax: f32, ay: f32, k: f32) {
        let tex = &self.plant[(seat as usize) % FACTIONS];
        let (w, h) = PLANT_SIZE;
        draw_texture_ex(
            tex,
            ax - PLANT_ORIGIN.0 * k,
            ay - PLANT_ORIGIN.1 * k,
            WHITE,
            DrawTextureParams {
                dest_size: Some(vec2(w * k, h * k)),
                ..Default::default()
            },
        );
    }

    /// 坦克：车体帧 + 炮塔层叠在同一锚点（两层同一相机、同一原点）。
    pub fn draw_tank(&self, seat: u8, dir: u8, frame: u8, ax: f32, ay: f32, k: f32) {
        let tex = &self.tank[(seat as usize) % FACTIONS];
        let (cw, ch) = TANK_CELL;
        let col = (dir as usize % TANK_COLS) as f32;
        let x = ax - TANK_ORIGIN.0 * k;
        let y = ay - TANK_ORIGIN.1 * k;
        let dest = Some(vec2(cw * k, ch * k));
        for row in [frame as usize % FRAMES, TANK_TURRET_ROW] {
            draw_texture_ex(
                tex,
                x,
                y,
                WHITE,
                DrawTextureParams {
                    dest_size: dest,
                    source: Some(Rect::new(col * cw, row as f32 * ch, cw, ch)),
                    ..Default::default()
                },
            );
        }
    }
}

/// 资产根目录：`SHOWME_ART_DIR` 覆盖，否则用编译期定位的仓库内路径。
fn art_dir() -> PathBuf {
    if let Ok(d) = std::env::var("SHOWME_ART_DIR") {
        return PathBuf::from(d);
    }
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/sprites"))
}

fn load_texture(path: &Path) -> Option<Texture2D> {
    let bytes = std::fs::read(path).ok()?;
    let tex = Texture2D::from_file_with_format(&bytes, Some(ImageFormat::Png));
    // 像素风：必须最近邻，否则缩放会糊成一片。
    tex.set_filter(FilterMode::Nearest);
    Some(tex)
}

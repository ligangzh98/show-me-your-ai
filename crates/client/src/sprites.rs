//! 离线烘焙精灵（Blender 方案 B）。
//!
//! 全部 9 个条目（4 建筑 + 5 单位）由 Blender 离线渲染 → 量化 → 描边
//! （见 `tools/art/blender_models.py` 与 `tools/art/make_sprites.py`），
//! 客户端只负责按**游戏投影**贴图：
//!
//! - 规格（单格尺寸 / 锚点 / 朝向数 / 帧数 / 是否带炮塔层）由
//!   [`crate::sprites_meta`] 提供（脚本生成，勿手改）；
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
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::sprites_meta::{self, Meta};

/// 阵营套数（与 `art::FACTION` 一致）。
pub const FACTIONS: usize = 8;

/// 已加载的精灵集：条目 key → 每阵营一张图集。
pub struct Sprites {
    sets: BTreeMap<&'static str, Vec<Texture2D>>,
}

impl Sprites {
    /// 从磁盘逐条目加载：某个条目的文件缺失/损坏只跳过该条目（打印一次警告），
    /// 其余条目照常可用——缺失条目在 `draw` 返回 `false` 走程序化几何回退。
    /// 全部条目都缺失时返回 `None`。
    pub fn load() -> Option<Self> {
        let dir = art_dir();
        let mut sets = BTreeMap::new();
        for meta in sprites_meta::SPRITES {
            let mut texs = Vec::with_capacity(FACTIONS);
            let mut ok = true;
            for i in 0..FACTIONS {
                match load_texture(&dir.join(meta.key).join(format!("f{i}.png"))) {
                    Some(t) => texs.push(t),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                sets.insert(meta.key, texs);
            } else {
                eprintln!(
                    "[client] 精灵条目 {} 加载失败（{}），跳过 → 程序化几何",
                    meta.key,
                    dir.display()
                );
            }
        }
        if sets.is_empty() {
            None
        } else {
            Some(Self { sets })
        }
    }

    /// 已加载条目数（启动日志用）。
    pub fn len(&self) -> usize {
        self.sets.len()
    }

    /// 贴图：`ax/ay` = 脚底中心的地面投影点，`k` = zoom/64。
    ///
    /// `dir` = 车体/整体朝向，`turret_dir` = 炮塔朝向（只有 `meta.turret` 的条目
    /// 用得上；没有炮塔层的条目忽略它）。返回 `false` 表示该 key 没有精灵
    /// （调用方退回程序化几何）。建筑走 `dir=0, frame=0`。
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        key: &str,
        seat: u8,
        dir: u8,
        turret_dir: u8,
        frame: u8,
        ax: f32,
        ay: f32,
        k: f32,
    ) -> bool {
        let (Some(tex), Some(m)) = (self.sets.get(key), sprites_meta::meta(key)) else {
            return false;
        };
        let tex = &tex[(seat as usize) % FACTIONS];
        let (cw, ch) = m.cell;
        let x = ax - m.origin.0 * k;
        let y = ay - m.origin.1 * k;
        let dest = Some(vec2(cw * k, ch * k));
        let col = if m.dirs > 1 { dir % m.dirs } else { 0 };
        let row_main = if m.frames > 1 { frame % m.frames } else { 0 };
        // PF10：固定 2 槽数组，避免每实体每帧分配 Vec。
        let mut rows: [Option<(u8, u8)>; 2] = [Some((row_main, col)), None];
        if m.turret {
            rows[1] = Some((m.frames, turret_dir % m.dirs));
        }
        for (row, c) in rows.into_iter().flatten() {
            draw_texture_ex(
                tex,
                x,
                y,
                WHITE,
                DrawTextureParams {
                    dest_size: dest,
                    source: Some(Rect::new(c as f32 * cw, row as f32 * ch, cw, ch)),
                    ..Default::default()
                },
            );
        }
        true
    }

    /// 侧栏 / 选择面板的图标：把首帧按比例塞进 `size × size` 的框里。
    ///
    /// 图标不参与游戏投影，只求「一眼认出是谁」：等比缩到框内，
    /// 锚点放在框的中下部（建筑与单位混排时看着齐）。
    pub fn draw_icon(&self, key: &str, seat: u8, x: f32, y: f32, size: f32) -> bool {
        let (Some(tex), Some(m)) = (self.sets.get(key), sprites_meta::meta(key)) else {
            return false;
        };
        let tex = &tex[(seat as usize) % FACTIONS];
        let (cw, ch) = m.cell;
        let k = (size * 0.80 / cw.max(ch)).min(size * 0.80 / ch.max(1.0));
        let w = cw * k;
        let h = ch * k;
        let (ox, oy) = (m.origin.0 * k, m.origin.1 * k);
        draw_texture_ex(
            tex,
            x + size * 0.5 - ox,
            y + size * 0.86 - oy,
            WHITE,
            DrawTextureParams {
                dest_size: Some(vec2(w, h)),
                source: Some(Rect::new(0.0, 0.0, cw, ch)),
                ..Default::default()
            },
        );
        true
    }

    /// 条目 key 的元数据（接触表等调试用途）。
    pub fn all_meta() -> &'static [Meta] {
        sprites_meta::SPRITES
    }
}

/// 资产根目录优先级（纯函数便于单测）：
/// 1. 环境变量 `SHOWME_ART_DIR`；
/// 2. 当前工作目录下的 `assets/sprites`（`ensure_project_root` 之后调用）；
/// 3. 编译期定位的仓库内路径（开发兜底）。
pub fn art_dir_for(env: Option<&str>, cwd: &Path, manifest: &Path) -> PathBuf {
    if let Some(d) = env.filter(|s| !s.is_empty()) {
        return PathBuf::from(d);
    }
    let cwd_assets = cwd.join("assets").join("sprites");
    if cwd_assets.is_dir() {
        return cwd_assets;
    }
    manifest.to_path_buf()
}

/// 运行时资产根目录。
fn art_dir() -> PathBuf {
    let env = std::env::var("SHOWME_ART_DIR").ok();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let manifest = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/sprites"));
    art_dir_for(env.as_deref(), &cwd, &manifest)
}

/// 扫描目录得到**完整可用**的精灵条目 key 列表（每个阵营帧 f0..f7 都在磁盘上）。
/// 不创建纹理（无需 macroquad 上下文），供加载与单测使用。
#[allow(dead_code)]
pub fn scan_sprite_entries(dir: &Path) -> Vec<&'static str> {
    sprites_meta::SPRITES
        .iter()
        .filter(|meta| {
            (0..FACTIONS).all(|i| dir.join(meta.key).join(format!("f{i}.png")).is_file())
        })
        .map(|meta| meta.key)
        .collect()
}

fn load_texture(path: &Path) -> Option<Texture2D> {
    let bytes = std::fs::read(path).ok()?;
    let tex = Texture2D::from_file_with_format(&bytes, Some(ImageFormat::Png));
    // 像素风：必须最近邻，否则缩放会糊成一片。
    tex.set_filter(FilterMode::Nearest);
    Some(tex)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "showme_sprites_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create tmp dir");
        dir
    }

    #[test]
    fn test_art_dir_env_override() {
        let p = art_dir_for(Some("X"), Path::new("/cwd"), Path::new("/manifest"));
        assert_eq!(p, PathBuf::from("X"));
    }

    #[test]
    fn test_art_dir_prefers_cwd_assets() {
        let cwd = unique_tmp("cwd_assets");
        let assets = cwd.join("assets").join("sprites");
        std::fs::create_dir_all(&assets).expect("mkdir assets");
        let p = art_dir_for(None, &cwd, Path::new("/manifest"));
        assert_eq!(p, assets);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn test_art_dir_falls_back_to_manifest() {
        let cwd = unique_tmp("cwd_empty");
        let manifest = Path::new("/repo/assets/sprites");
        let p = art_dir_for(None, &cwd, manifest);
        assert_eq!(p, manifest);
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn test_scan_sprite_entries_partial() {
        let dir = unique_tmp("partial");
        let pp = dir.join("power_plant");
        std::fs::create_dir_all(&pp).expect("mkdir power_plant");
        for i in 0..FACTIONS {
            std::fs::write(pp.join(format!("f{i}.png")), b"not-a-real-png").expect("write png");
        }
        let got = scan_sprite_entries(&dir);
        assert_eq!(got, vec!["power_plant"]);
        assert!(sprites_meta::SPRITES.iter().any(|m| m.key != "power_plant"));
        assert!(!got.contains(&"tank"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

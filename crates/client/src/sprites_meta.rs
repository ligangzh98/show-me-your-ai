// 由 tools/art/make_sprites.py 生成，请勿手改。
// 尺寸 / 锚点单位：zoom=64 下的像素（游戏 1 格 = 64x32）。
// `dirs` = 图集列数（建筑 1、单位 8）；`frames` = 行数（不含炮塔行）。

/// 单个条目的精灵规格（每阵营一张图集）。
pub struct Meta {
    /// 条目 key（与 `render::sprite_key` 一致）。
    pub key: &'static str,
    /// 单格尺寸。
    pub cell: (f32, f32),
    /// 锚点（脚底中心）在格内的位置。
    pub origin: (f32, f32),
    /// 图集列数（朝向数）。
    pub dirs: u8,
    /// 图集行数（动画帧数，不含炮塔层）。
    pub frames: u8,
    /// 是否多一行炮塔层（坦克）。
    pub turret: bool,
}

/// 全部烘培精灵（顺序即加载顺序）。
pub const SPRITES: &[Meta] = &[
    Meta { key: "conyard", cell: (191.0, 190.0), origin: (102.0, 155.0), dirs: 1, frames: 1, turret: false },
    Meta { key: "power_plant", cell: (126.0, 158.0), origin: (63.0, 135.0), dirs: 1, frames: 1, turret: false },
    Meta { key: "refinery", cell: (179.0, 173.0), origin: (99.0, 143.0), dirs: 1, frames: 1, turret: false },
    Meta { key: "barracks", cell: (140.0, 149.0), origin: (73.0, 125.0), dirs: 1, frames: 1, turret: false },
    Meta { key: "war_factory", cell: (175.0, 170.0), origin: (93.0, 136.0), dirs: 1, frames: 1, turret: false },
    Meta { key: "miner", cell: (53.0, 47.0), origin: (26.0, 37.0), dirs: 8, frames: 4, turret: false },
    Meta { key: "mcv", cell: (122.0, 109.0), origin: (61.0, 87.0), dirs: 8, frames: 4, turret: false },
    Meta { key: "infantry", cell: (28.0, 44.0), origin: (14.0, 40.0), dirs: 8, frames: 4, turret: false },
    Meta { key: "tank", cell: (102.0, 61.0), origin: (51.0, 50.0), dirs: 8, frames: 4, turret: true },
    Meta { key: "bunker", cell: (67.0, 50.0), origin: (34.0, 38.0), dirs: 1, frames: 1, turret: false },
    Meta { key: "anti_tank_turret", cell: (54.0, 62.0), origin: (27.0, 52.0), dirs: 1, frames: 1, turret: false },
];

/// 按 key 查规格（找不到 = 未烘焙）。
pub fn meta(key: &str) -> Option<&'static Meta> {
    SPRITES.iter().find(|m| m.key == key)
}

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

use macroquad::prelude::*;

use engine::ruleset::{ItemCategory, ItemDef, Ruleset};
use engine::{EndState, MapData, Outcome, Verdict};
use protocol::{EntityView, Observation, PlayerId, ProductionCategory};

use crate::input::{
    entity_cells, menu_rows, minimap_rect, placement_ok, screen_to_grid, UiState, MINIMAP_SIZE,
};

/// 一帧画面所需的全部只读数据。
pub struct Scene<'a> {
    /// 最新观察（`None` = 尚未收到帧）。
    pub obs: Option<&'a Observation>,
    /// 本地静态地图。
    pub map: &'a MapData,
    /// 本地静态规则表。
    pub rules: &'a Ruleset,
    /// 输入层状态（相机/选择/放置/生产单）。
    pub ui: &'a UiState,
    /// 终局裁决（引擎回包；`None` = 未终局）。
    pub end: Option<&'a EndState>,
    /// 连接已关闭（TCP 对端收尾）。
    pub closed: bool,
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

/// 实体短标签（ASCII，macroquad 内置字体无 CJK）——**由规则表能力字段派生**，
/// 不依赖条目 id 顺序（id 是数据表序，不是协议契约）。
fn kind_tag(def: &ItemDef) -> &'static str {
    if def.can_deploy && def.produces_conyard {
        "MCV"
    } else if def.is_conyard {
        "CY"
    } else if def.is_refinery {
        "REF"
    } else if def.mine_ore.is_some() {
        "MIN"
    } else if def.produces == Some(ItemCategory::Infantry) {
        "BRK"
    } else if def.produces == Some(ItemCategory::Vehicle) {
        "FAC"
    } else if def.power > 0 {
        "PWR"
    } else if def.category == ItemCategory::Infantry {
        "INF"
    } else if def.category == ItemCategory::Vehicle {
        "VEH"
    } else {
        "BLD"
    }
}

/// 单位（步兵/载具/矿车/MCV）画成圆点、建筑画成方块 —— 眼一瞄就分得出两类。
fn kind_is_unit(def: &ItemDef) -> bool {
    def.category != ItemCategory::Building
}

/// 绘制一帧。
pub fn draw(scene: &Scene) {
    clear_background(Color::new(0.07, 0.08, 0.10, 1.0));
    draw_ground(scene);
    draw_entities(scene);
    draw_ghost(scene);
    draw_drag(scene);
    draw_hud(scene);
    if scene.ui.menu_open && !scene.ui.spectator {
        draw_menu(scene);
    }
    draw_queue(scene);
    draw_minimap(scene);
    draw_legend(scene);
    draw_status(scene);
    draw_banner(scene);
}

/// 地面：可走/可建/矿脉分色（本地地图数据；协议不下发地图）。
fn draw_ground(scene: &Scene) {
    let Scene { map, ui, .. } = scene;
    let (sw, sh) = (screen_width(), screen_height());
    let (x0, y0, x1, y1) = ui.camera.view_world_rect((sw, sh));
    let cx0 = x0.floor().max(0.0) as u32;
    let cy0 = y0.floor().max(0.0) as u32;
    let cx1 = x1.ceil().min(map.w as f32) as u32;
    let cy1 = y1.ceil().min(map.h as f32) as u32;
    let z = ui.camera.zoom;
    for cy in cy0..cy1 {
        for cx in cx0..cx1 {
            let idx = (cy * map.w + cx) as usize;
            let color = if map.ore[idx] > 0 {
                Color::new(0.62, 0.50, 0.12, 1.0) // 矿脉：金
            } else if map.walk[idx] == 0 {
                Color::new(0.09, 0.09, 0.11, 1.0) // 不可走：近黑
            } else if map.build[idx] == 0 {
                Color::new(0.12, 0.12, 0.15, 1.0) // 可走不可建
            } else {
                Color::new(0.13, 0.17, 0.13, 1.0) // 可走可建
            };
            let (px, py) = ui.camera.world_to_screen((sw, sh), cx as f32, cy as f32);
            draw_rectangle(px, py, z + 1.0, z + 1.0, color);
            if map.ore[idx] > 0 {
                // 矿脉纹理：小方点，避免整片金色看起来像建筑。
                let d = (z * 0.22).max(1.0);
                let dot = Color::new(0.86, 0.72, 0.24, 0.85);
                for (fx, fy) in [(0.25, 0.25), (0.7, 0.3), (0.35, 0.7), (0.75, 0.72)] {
                    draw_rectangle(px + z * fx, py + z * fy, d, d, dot);
                }
            }
        }
    }
    // 网格线（放大到一定倍率才画，避免糊成一片）。
    if z >= 14.0 {
        let grid = Color::new(1.0, 1.0, 1.0, 0.055);
        for cy in cy0..=cy1 {
            let (_, py) = ui.camera.world_to_screen((sw, sh), 0.0, cy as f32);
            draw_line(0.0, py, sw, py, 1.0, grid);
        }
        for cx in cx0..=cx1 {
            let (px, _) = ui.camera.world_to_screen((sw, sh), cx as f32, 0.0);
            draw_line(px, 0.0, px, sh, 1.0, grid);
        }
    }
}

/// 实体：建筑 = 方块（带顶面高光），单位 = 圆点；块内画短标签（MCV/CY/PWR/...）；
/// 血条、选中框、悬停提示。
fn draw_entities(scene: &Scene) {
    let Scene { obs, map: _, rules, ui, .. } = scene;
    let (sw, sh) = (screen_width(), screen_height());
    let Some(obs) = obs else { return };
    for e in &obs.entities {
        let (cx, cy, w, h) = entity_cells(rules, e);
        let (px, py) = ui.camera.world_to_screen((sw, sh), cx as f32, cy as f32);
        let (wpx, hpx) = (w as f32 * ui.camera.zoom, h as f32 * ui.camera.zoom);
        if px + wpx < 0.0 || py + hpx < 0.0 || px > sw || py > sh {
            continue;
        }
        let def = rules.items.get(&e.kind);
        let color = owner_color(e.owner, ui.slot, ui.spectator);
        let unit = def.map(kind_is_unit).unwrap_or(false);
        if unit {
            // 单位：圆点（比建筑小一圈，边缘可见地面）。
            let r = (wpx.min(hpx) * 0.36).max(3.0);
            let (mx, my) = (px + wpx / 2.0, py + hpx / 2.0);
            draw_circle(mx, my, r, color);
            draw_circle_lines(mx, my, r, 1.5, Color::new(0.0, 0.0, 0.0, 0.85));
        } else {
            // 建筑：方块 + 顶部高光条（俯视屋顶感）。
            draw_rectangle(px + 1.0, py + 1.0, wpx - 2.0, hpx - 2.0, color);
            draw_rectangle(px + 1.0, py + 1.0, wpx - 2.0, (hpx * 0.18).max(2.0), Color::new(1.0, 1.0, 1.0, 0.22));
            draw_rectangle_lines(px + 1.0, py + 1.0, wpx - 2.0, hpx - 2.0, 1.5, Color::new(0.0, 0.0, 0.0, 0.85));
        }
        // 短标签（块够大才画）。
        if let Some(def) = def {
            if wpx >= 20.0 && hpx >= 13.0 {
                let tag = kind_tag(def);
                let size = (hpx * 0.42).clamp(9.0, 18.0);
                let dim = measure_text(tag, None, size as u16, 1.0);
                draw_text(
                    tag,
                    px + wpx / 2.0 - dim.width / 2.0,
                    py + hpx / 2.0 + dim.height / 2.0 - 1.0,
                    size,
                    Color::new(0.03, 0.03, 0.05, 0.92),
                );
            }
        }
        // 血条（满血 = 规则表 hp）。
        let max_hp = def.map(|d| d.hp).unwrap_or(e.hp.max(1));
        let frac = (e.hp as f32 / max_hp as f32).clamp(0.0, 1.0);
        let hp_color = if frac > 0.6 {
            Color::new(0.25, 0.85, 0.35, 1.0)
        } else if frac > 0.3 {
            Color::new(0.95, 0.85, 0.25, 1.0)
        } else {
            Color::new(0.95, 0.25, 0.25, 1.0)
        };
        draw_rectangle(px + 1.0, py - 5.0, (wpx - 2.0) * frac, 3.0, hp_color);
        // 选中框。
        if ui.selection.contains(&e.id) {
            draw_rectangle_lines(px, py, wpx, hpx, 2.0, Color::new(1.0, 1.0, 1.0, 0.95));
        }
    }
    // 悬停提示：鼠标所在格的实体（名称由能力字段派生 + 血量/归属）。
    let at = screen_to_grid(&ui.camera, (sw, sh), ui.cursor.0, ui.cursor.1);
    if let Some(e) = obs.entities.iter().find(|e| {
        let (cx, cy, w, h) = entity_cells(rules, e);
        i64::from(at.x) >= cx
            && i64::from(at.x) < cx + w
            && i64::from(at.y) >= cy
            && i64::from(at.y) < cy + h
    }) {
        if let Some(def) = rules.items.get(&e.kind) {
            let max_hp = def.hp.max(1);
            let text = format!(
                "{}  hp {}/{}  seat {}  id {}",
                kind_tag(def),
                e.hp,
                max_hp,
                e.owner,
                e.id
            );
            let dim = measure_text(&text, None, 18, 1.0);
            let (tx, ty) = (ui.cursor.0 + 16.0, ui.cursor.1 + 22.0);
            draw_rectangle(tx - 6.0, ty - 16.0, dim.width + 12.0, 24.0, Color::new(0.0, 0.0, 0.0, 0.75));
            draw_text(&text, tx, ty, 18.0, WHITE);
        }
    }
}

/// 放置预览：合法绿框 / **非法格红框**（渲染层提示，引擎权威）。
fn draw_ghost(scene: &Scene) {
    let Scene { obs, map, rules, ui, .. } = scene;
    let Some(item) = ui.placing else { return };
    let Some(def) = rules.items.get(&item) else { return };
    let (sw, sh) = (screen_width(), screen_height());
    let at = screen_to_grid(&ui.camera, (sw, sh), ui.cursor.0, ui.cursor.1);
    let ents: Vec<EntityView> = obs.map(|o| o.entities.clone()).unwrap_or_default();
    let ok = placement_ok(map, rules, &ents, item, &at);
    let (px, py) = ui.camera.world_to_screen((sw, sh), at.x as f32, at.y as f32);
    let (wpx, hpx) = (
        def.footprint.0 as f32 * ui.camera.zoom,
        def.footprint.1 as f32 * ui.camera.zoom,
    );
    let (fill, edge) = if ok {
        (Color::new(0.20, 0.90, 0.30, 0.25), Color::new(0.20, 0.90, 0.30, 0.95))
    } else {
        (Color::new(0.95, 0.15, 0.15, 0.30), Color::new(0.95, 0.15, 0.15, 1.0))
    };
    draw_rectangle(px, py, wpx, hpx, fill);
    draw_rectangle_lines(px, py, wpx, hpx, if ok { 2.0 } else { 3.0 }, edge);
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

/// HUD：tick / 资金 / 电力 / 角色（旁观 = 每席位经济行）。
fn draw_hud(scene: &Scene) {
    let Scene { obs, ui, .. } = scene;
    let panel = Color::new(0.0, 0.0, 0.0, 0.55);
    draw_rectangle(8.0, 8.0, 320.0, if ui.spectator { 150.0 } else { 110.0 }, panel);
    let Some(obs) = obs else {
        draw_text("waiting for first observation...", 20.0, 40.0, 22.0, GRAY);
        return;
    };
    let role = if ui.spectator { "SPECTATOR (read-only)" } else { "PLAYER" };
    draw_text(&format!("tick {}  [{}]", obs.tick, role), 20.0, 36.0, 22.0, WHITE);
    if ui.spectator {
        // 上帝视角：全场经济（spectator_economy = 旁观特权字段）。
        if let Some(rows) = &obs.spectator_economy {
            for (i, (seat, eco)) in rows.iter().enumerate() {
                let y = 62.0 + i as f32 * 24.0;
                draw_text(
                    &format!(
                        "seat {}: funds {}  power {} / {}",
                        seat, eco.funds, eco.power_supply, eco.power_demand
                    ),
                    20.0,
                    y,
                    20.0,
                    owner_color(*seat, ui.slot, true),
                );
            }
        }
    } else {
        draw_text(&format!("funds {}", obs.economy.funds), 20.0, 62.0, 22.0, Color::new(0.95, 0.85, 0.25, 1.0));
        let power_color = if obs.economy.power_supply >= obs.economy.power_demand {
            Color::new(0.30, 0.85, 0.40, 1.0)
        } else {
            Color::new(0.95, 0.25, 0.25, 1.0)
        };
        draw_text(
            &format!("power {} / {}", obs.economy.power_supply, obs.economy.power_demand),
            20.0,
            88.0,
            22.0,
            power_color,
        );
        draw_text(&format!("selected {}", ui.selection.len()), 180.0, 88.0, 22.0, GRAY);
    }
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
    draw_text("[B] BUILD MENU (click item)", crate::input::MENU_X + 4.0, crate::input::MENU_Y - 6.0, 18.0, GRAY);
    for (item, rect) in rows {
        let Some(def) = rules.items.get(&item) else { continue };
        let name = match def.category {
            ItemCategory::Building => "BUILD",
            ItemCategory::Infantry => "TRAIN-INF",
            ItemCategory::Vehicle => "TRAIN-VEH",
        };
        let has_producer = obs
            .map(|o| {
                o.entities.iter().any(|e| {
                    e.owner == ui.slot
                        && rules
                            .items
                            .get(&e.kind)
                            .map(|d| match def.category {
                                ItemCategory::Building => d.is_conyard,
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
        draw_text(
            &format!("{name}  {item}  ${}", def.cost),
            rect.0 + 8.0,
            rect.1 + 24.0,
            20.0,
            row_color,
        );
    }
}

/// 生产队列条目（**服务端权威**：`Observation::production` 己方队列 +
/// `pending_placement` 完成未放置；Task 22 协议补全后不再用本地命令侧账）。
fn draw_queue(scene: &Scene) {
    let Some(obs) = scene.obs else { return };
    let rows = obs.production.len() + obs.pending_placement.len();
    if rows == 0 {
        return;
    }
    let (sw, _) = (screen_width(), screen_height());
    let x = sw - 340.0;
    let rows = rows.min(8);
    draw_rectangle(x - 8.0, 8.0, 340.0, rows as f32 * 24.0 + 30.0, Color::new(0.0, 0.0, 0.0, 0.55));
    draw_text("PRODUCTION (server)", x, 32.0, 18.0, GRAY);
    let mut i = 0usize;
    for q in obs.production.iter().take(8) {
        let y = 56.0 + i as f32 * 24.0;
        let kind = match q.category {
            ProductionCategory::Building => "build",
            ProductionCategory::Infantry => "inf",
            ProductionCategory::Vehicle => "veh",
        };
        let pct = if q.total == 0 { 0 } else { q.progress.saturating_mul(100) / q.total };
        draw_text(
            &format!("{kind} item {}  {pct}%", q.item),
            x,
            y,
            18.0,
            Color::new(0.85, 0.90, 1.0, 0.9),
        );
        i += 1;
    }
    for item in obs.pending_placement.iter().take(8 - i.min(8)) {
        let y = 56.0 + i as f32 * 24.0;
        draw_text(
            &format!("place item {item}  READY"),
            x,
            y,
            18.0,
            Color::new(0.45, 0.95, 0.55, 0.95),
        );
        i += 1;
    }
}

/// 小地图：实体点（本地由 Observation 实体绘制）+ 视口框 + 边框。
fn draw_minimap(scene: &Scene) {
    let Scene { obs, map, ui, .. } = scene;
    let (sw, sh) = (screen_width(), screen_height());
    let (mx, my, mw, mh) = minimap_rect((sw, sh));
    draw_rectangle(mx, my, mw, mh, Color::new(0.05, 0.06, 0.08, 0.9));
    let sx = mw / map.w as f32;
    let sy = mh / map.h as f32;
    // 矿脉（地形，画成暗金小点，与实体区分）。
    for cy in 0..map.h {
        for cx in 0..map.w {
            if map.ore[(cy * map.w + cx) as usize] > 0 {
                let px = mx + cx as f32 * sx;
                let py = my + cy as f32 * sy;
                draw_rectangle(px, py, sx.max(1.0), sy.max(1.0), Color::new(0.55, 0.44, 0.10, 0.9));
            }
        }
    }
    if let Some(obs) = obs {
        for e in &obs.entities {
            let (cx, cy, w, h) = entity_cells(scene.rules, e);
            let px = mx + (cx as f32 + w as f32 / 2.0) * sx;
            let py = my + (cy as f32 + h as f32 / 2.0) * sy;
            let dot = (w as f32 * sx).max(2.0);
            draw_rectangle(px - dot / 2.0, py - dot / 2.0, dot, dot, owner_color(e.owner, ui.slot, ui.spectator));
        }
    }
    // 视口框。
    let (x0, y0, x1, y1) = ui.camera.view_world_rect((sw, sh));
    let rx = mx + x0.clamp(0.0, map.w as f32) * sx;
    let ry = my + y0.clamp(0.0, map.h as f32) * sy;
    let rw = ((x1 - x0) * sx).min(mw);
    let rh = ((y1 - y0) * sy).min(mh);
    draw_rectangle_lines(rx, ry, rw, rh, 1.5, Color::new(1.0, 1.0, 1.0, 0.9));
    draw_rectangle_lines(mx, my, mw, mh, 1.0, Color::new(1.0, 1.0, 1.0, 0.5));
    let _ = MINIMAP_SIZE;
}

/// 图例：席位配色 + 地形 + 「圆=单位 / 方=建筑」——一眼看懂的素颜说明。
fn draw_legend(scene: &Scene) {
    let Scene { obs, ui, .. } = scene;
    let (_, sh) = (screen_width(), screen_height());
    let x = 12.0;
    let y = sh - 78.0;
    draw_rectangle(x - 4.0, y - 18.0, 360.0, 32.0, Color::new(0.0, 0.0, 0.0, 0.5));
    let mut cx = x;
    let seats: Vec<PlayerId> = match obs {
        Some(o) => {
            let mut v: Vec<PlayerId> = o.entities.iter().map(|e| e.owner).collect();
            v.sort_unstable();
            v.dedup();
            v
        }
        None => vec![ui.slot],
    };
    for seat in seats.iter().take(4) {
        let c = owner_color(*seat, ui.slot, ui.spectator);
        draw_rectangle(cx, y - 11.0, 11.0, 11.0, c);
        let label = if !ui.spectator && *seat == ui.slot {
            format!("YOU({seat})")
        } else {
            format!("seat {seat}")
        };
        draw_text(&label, cx + 15.0, y, 16.0, WHITE);
        cx += 15.0 + measure_text(&label, None, 16, 1.0).width + 14.0;
    }
    draw_text("circle=unit  square=building  hover=info", x + 232.0, y, 15.0, Color::new(0.8, 0.85, 0.9, 0.85));
}

/// 状态栏（最近操作反馈）。
fn draw_status(scene: &Scene) {
    let (sw, sh) = (screen_width(), screen_height());
    draw_rectangle(8.0, sh - 44.0, sw - 16.0, 36.0, Color::new(0.0, 0.0, 0.0, 0.55));
    let text = if scene.ui.status.is_empty() {
        "LMB drag=select  RMB=move/attack  B=build  D=deploy  Esc=cancel  F10=resign  arrows=pan  wheel=zoom".to_string()
    } else {
        scene.ui.status.clone()
    };
    draw_text(&text, 20.0, sh - 20.0, 20.0, WHITE);
}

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
        match end.outcome {
            Outcome::Winner(p) => format!("WINNER: SEAT {p}"),
            Outcome::Draw => "DRAW".to_string(),
        }
    } else {
        match end.detail.get(&scene.ui.slot).map(|r| r.verdict) {
            Some(Verdict::Win) => "VICTORY".to_string(),
            Some(Verdict::Lose) => "DEFEAT".to_string(),
            Some(Verdict::Draw) => "DRAW".to_string(),
            None => match end.outcome {
                Outcome::Winner(p) => format!("WINNER: SEAT {p}"),
                Outcome::Draw => "DRAW".to_string(),
            },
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



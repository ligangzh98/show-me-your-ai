//! UI chrome（RA 风格）：右侧竖栏（雷达 / 三页签 / 图标网格 / 电力 / 资金）、
//! 左下选中面板、底部消息条、上下文光标徽标。
//!
//! # 语义契约（零模拟逻辑）
//!
//! - 所有数值来自 [`protocol::Observation`]：`economy`（己方）/`spectator_economy`
//!   （旁观全场）/`production`（权威队列进度）/`entities`（图标可用性、选中）。
//! - **图标 = 同一份几何缩略渲染**（[`crate::art`]），与场上建筑同源。
//! - 文案全部走 [`crate::l10n`]：有 CJK 字体即中文，否则英文（不显示豆腐块）。

use macroquad::prelude::*;

use engine::ruleset::{ItemCategory, Ruleset};
use engine::MapData;
use protocol::{Observation, PlayerId, PlayerResultView, ProductionCategory};

/// 自己是否已出局：不在 `alive_players` 且 `eliminated` 有自己 → 返回个人结果。
/// `alive_players` 为空（旧宿主/尚未收到帧）一律 `None`（不误判失败）。
pub fn own_elimination(obs: &Observation, slot: PlayerId) -> Option<PlayerResultView> {
    if obs.alive_players.is_empty() || obs.alive_players.contains(&slot) {
        return None;
    }
    obs.eliminated.iter().find(|(seat, _)| *seat == slot).map(|(_, r)| *r)
}

use crate::art;
use crate::l10n::{self, Lang};

pub const SIDEBAR_W: f32 = 236.0;
pub const RADAR: f32 = 168.0;
const CELL: f32 = 68.0;
const GAP: f32 = 4.0;

fn c(hex: u32) -> Color {
    art::c(hex)
}

const PANEL: u32 = 0x14181c;
const PANEL_DARK: u32 = 0x0c0e10;
const EDGE_LIGHT: u32 = 0x46505c;
const EDGE_DARK: u32 = 0x101214;
const TEXT: u32 = 0xc8d2dc;
const TEXT_DIM: u32 = 0x8a97a6;
const ACCENT: u32 = 0xd8b23a;

fn panel(x: f32, y: f32, w: f32, h: f32, fill: u32, inset: bool) {
    draw_rectangle(x, y, w, h, c(fill));
    if inset {
        draw_line(x, y, x + w, y, 1.0, c(EDGE_DARK));
        draw_line(x, y, x, y + h, 1.0, c(EDGE_DARK));
        draw_line(x, y + h, x + w, y + h, 1.0, c(EDGE_LIGHT));
        draw_line(x + w, y, x + w, y + h, 1.0, c(EDGE_LIGHT));
    } else {
        draw_line(x, y, x + w, y, 1.0, c(EDGE_LIGHT));
        draw_line(x, y, x, y + h, 1.0, c(EDGE_LIGHT));
        draw_line(x, y + h, x + w, y + h, 1.0, c(EDGE_DARK));
        draw_line(x + w, y, x + w, y + h, 1.0, c(EDGE_DARK));
    }
}

fn bar(x: f32, y: f32, w: f32, h: f32, frac: f32, col: Color) {
    draw_rectangle(x, y, w, h, c(0x161a1e));
    draw_rectangle_lines(x, y, w, h, 1.0, c(EDGE_DARK));
    let fw = ((w - 2.0) * frac.clamp(0.0, 1.0)).max(0.0);
    if fw > 0.0 {
        draw_rectangle(x + 1.0, y + 1.0, fw, h - 2.0, col);
    }
}

fn draw_icon(
    kind: u32,
    rules: &Ruleset,
    seat: PlayerId,
    x: f32,
    y: f32,
    size: f32,
    sprites: Option<&crate::sprites::Sprites>,
) {
    let def = rules.items.get(&kind);
    // 有烘焙精灵就直接贴（与场上同一套美术），否则退回程序化几何。
    if let Some(sp) = sprites {
        if let Some(key) = crate::render::sprite_key_for_icon(def) {
            if sp.draw_icon(key, seat, x, y, size) {
                return;
            }
        }
    }
    let is_unit = def.map(|d| !d.is_structure()).unwrap_or(false);
    let model_id = if is_unit {
        if def.map(|d| d.mine_ore.is_some()).unwrap_or(false) {
            art::MODEL_HARVESTER
        } else if def.map(|d| d.category == ItemCategory::Infantry).unwrap_or(false) {
            art::MODEL_INFANTRY
        } else {
            art::MODEL_TANK
        }
    } else {
        kind
    };
    let cam = art::IsoCam {
        cx: 1.5,
        cy: 1.5,
        zoom: size * 0.235,
        off: (x + size / 2.0 - screen_width() / 2.0, y + size * 0.36 - screen_height() / 2.0),
    };
    art::draw_model(
        &cam,
        (screen_width(), screen_height()),
        model_id,
        || {
            if is_unit {
                match model_id {
                    art::MODEL_HARVESTER => art::harvester(0),
                    art::MODEL_INFANTRY => art::infantry(0),
                    _ => art::tank(0),
                }
            } else {
                art::building_for(kind, rules)
            }
        },
        (0.0, 0.0),
        seat,
        1.0,
        0,
    );
}

/// 侧栏页签归属：0 建造（核心建筑）/ 1 防御（带武器建筑）/ 2 步兵 / 3 载具。
pub fn sidebar_tab(def: &engine::ruleset::ItemDef) -> usize {
    match def.category {
        ItemCategory::Building => 0,
        ItemCategory::Defense => 1,
        ItemCategory::Infantry => 2,
        ItemCategory::Vehicle => 3,
    }
}

/// 电力状态（供/需 → 条形比例、颜色、状态文案）：RA2 的**绿/黄/红**三档。
///
/// - `demand == 0`：无负载（灰，条形满）
/// - `supply < demand`：**缺电**（红，条形 = 供需比，会闪框）
/// - `supply < 1.25 × demand`：**电力紧张**（黄，条形满）
/// - 其余：**电力充足**（绿，条形满 + 需求刻度）
pub fn power_status(supply: i64, demand: i64, zh: bool) -> (f32, u32, &'static str) {
    let lang = Lang::from_zh(zh);
    let (frac, col, key) = if demand <= 0 {
        (1.0, 0x5a6470, "power_idle")
    } else if supply < demand {
        (
            (supply.max(0) as f32 / demand as f32).clamp(0.0, 1.0),
            0xd84a4a,
            "power_low",
        )
    } else if i128::from(supply) * 4 < i128::from(demand) * 5 {
        (1.0, 0xd8b23a, "power_tight")
    } else {
        (1.0, 0x78c878, "power_ok")
    };
    (frac, col, l10n::ui(lang, key))
}

/// 该条目现在能不能下单（渲染层预判；引擎仍权威）。
/// 返回 `(可下单, 不可下单原因)`。
///
/// **与 `engine::economy::production::apply_enqueue` 同口径，改一处必须改另一处**
/// （P4 C7 已知债务：生产前置暂无共享纯函数导出；队列上限读
/// `rules.max_queue_per_category`，建筑单槽含待放置见 E5）。
pub fn can_enqueue(
    lang: Lang,
    obs: Option<&Observation>,
    rules: &Ruleset,
    slot: PlayerId,
    kind: u32,
) -> (bool, &'static str) {
    let Some(def) = rules.items.get(&kind) else {
        return (false, l10n::ui(lang, "unknown_item"));
    };
    if def.build_method().is_some() {
        return (false, l10n::ui(lang, "cannot_produce"));
    }
    let obs = match obs {
        Some(o) => o,
        None => return (false, l10n::ui(lang, "waiting_obs")),
    };
    // 欠款入队（引擎 0.30.0 起）：不再按手头资金置灰——按进度一点一点扣。
    // 生产前置：建筑要建造厂；步兵要兵营；载具要车厂（含矿车）。
    // **在建不算**（MCV → 建造厂施工过渡态）：引擎同口径拒绝，客户端必须提前
    // 置灰并给出原因，否则点击「看起来可用」但引擎静默拒，手感像点击失灵。
    let mut building_conyard = false; // 有建造厂但在施工中
    let has_producer = obs.entities.iter().any(|e| {
        if e.owner != slot {
            return false;
        }
        let d = match rules.items.get(&e.kind) {
            Some(d) => d,
            None => return false,
        };
        let kind_ok = match def.category {
            ItemCategory::Building | ItemCategory::Defense => d.is_conyard,
            c => d.produces == Some(c),
        };
        if !kind_ok {
            return false;
        }
        if e.constructing.is_some() {
            building_conyard = true;
            return false;
        }
        true
    });
    if !has_producer {
        if building_conyard {
            return (false, l10n::ui(lang, "conyard_under_construction"));
        }
        return (false, l10n::ui(lang, "missing_producer"));
    }
    // 前置建筑（`requires`）：需要该席位已完成的对应建筑（如兵营）。
    if let Some(req) = def.requires {
        let has_req = obs
            .entities
            .iter()
            .any(|e| e.owner == slot && e.kind == req && e.constructing.is_none());
        if !has_req {
            return (false, l10n::ui(lang, "missing_required_building"));
        }
    }
    // 建筑类各自独立单槽：核心建筑（Building）与防御建筑（Defense）互不占用；
    // 同槽已有在建/待放置才不可再下单（与引擎 apply_enqueue 同口径）。
    if def.category.is_structure() {
        let slot = if def.category == ItemCategory::Defense {
            ProductionCategory::Defense
        } else {
            ProductionCategory::Building
        };
        let busy = obs.production.iter().any(|q| q.category == slot)
            || obs.pending_placement.iter().any(|&item| {
                rules
                    .items
                    .get(&item)
                    .map(|d| d.category == def.category)
                    .unwrap_or(false)
            });
        if busy {
            return (false, l10n::ui(lang, "already_building"));
        }
    } else {
        // 单位同类别队列上限读规则表（P6 R1：`max_queue_per_category`，默认 100）。
        let want = match def.category {
            ItemCategory::Infantry => ProductionCategory::Infantry,
            _ => ProductionCategory::Vehicle,
        };
        let queued = obs.production.iter().filter(|q| q.category == want).count();
        if queued >= rules.max_queue_per_category {
            return (false, l10n::ui(lang, "queue_full"));
        }
    }
    (true, "")
}

/// 该页签对应的生产进度：建造页/防御页都来自 Building 队列，按队列条目归属页签匹配。
fn progress_for(
    obs: Option<&Observation>,
    rules: &Ruleset,
    tab: usize,
) -> Option<(u32, u64, u64)> {
    let obs = obs?;
    obs.production
        .iter()
        .find(|q| rules.items.get(&q.item).map(|d| sidebar_tab(d) == tab).unwrap_or(false))
        .map(|q| (q.item, q.progress, q.total))
}

/// 旁观时该显示哪一方的经济：优先「正在看的那一席」，否则退回列表第一席。
///
/// 之前直接取 `first()`，而列表按席位号升序 → 永远显示席位 0（对手），
/// 观战自己那一方时会看到「莫名其妙在花的钱」。
pub fn pick_spectator_economy(
    rows: Option<&[(PlayerId, protocol::EconomySummary)]>,
    seat: Option<PlayerId>,
) -> Option<(PlayerId, (i64, i64, i64))> {
    let rows = rows?;
    let picked = seat
        .and_then(|s| rows.iter().find(|(p, _)| *p == s))
        .or_else(|| rows.first())?;
    Some((
        picked.0,
        (picked.1.funds, picked.1.power_supply, picked.1.power_demand),
    ))
}

/// 雷达地形纹理缓存（PF9）：1 像素 = 1 格，仅矿量/地图变化时更新像素。
struct RadarCache {
    w: u32,
    h: u32,
    /// 地图数据身份（切换地图时重建纹理）。
    map_id: (usize, usize, usize),
    img: Image,
    tex: Texture2D,
    last_ore: Vec<u32>,
}

thread_local! {
    static RADAR_CACHE: std::cell::RefCell<Option<RadarCache>> =
        const { std::cell::RefCell::new(None) };
}

fn radar_cell_color(map: &MapData, ore: &[u32], idx: usize) -> Color {
    if ore.get(idx).copied().unwrap_or(0) > 0 {
        c(art::ORE[1])
    } else if map.walk[idx] == 0 {
        c(art::ROCK[1])
    } else if map.build[idx] == 0 {
        c(art::WATER[1])
    } else {
        c(art::GRASS[3])
    }
}

/// 取（必要时新建/更新）雷达地形纹理。
fn radar_texture(map: &MapData, ore: &[u32]) -> Texture2D {
    RADAR_CACHE.with(|slot| {
        let map_id = (
            map.walk.as_ptr() as usize,
            map.build.as_ptr() as usize,
            map.ore.as_ptr() as usize,
        );
        let mut borrow = slot.borrow_mut();
        let need_new = borrow.as_ref().map_or(true, |rc| {
            rc.w != map.w || rc.h != map.h || rc.map_id != map_id
        });
        if need_new {
            let mut img = Image::gen_image_color(map.w as u16, map.h as u16, Color::new(0.0, 0.0, 0.0, 1.0));
            let mut last_ore = Vec::with_capacity(ore.len());
            for gy in 0..map.h {
                for gx in 0..map.w {
                    let idx = (gy * map.w + gx) as usize;
                    let rem = ore.get(idx).copied().unwrap_or(0);
                    last_ore.push(rem);
                    img.set_pixel(gx, gy, radar_cell_color(map, ore, idx));
                }
            }
            let tex = Texture2D::from_image(&img);
            tex.set_filter(FilterMode::Nearest);
            *borrow = Some(RadarCache {
                w: map.w,
                h: map.h,
                map_id,
                img,
                tex,
                last_ore,
            });
            return borrow.as_ref().unwrap().tex.clone();
        }
        let rc = borrow.as_mut().unwrap();
        let mut dirty = false;
        for gy in 0..map.h {
            for gx in 0..map.w {
                let idx = (gy * map.w + gx) as usize;
                let rem = ore.get(idx).copied().unwrap_or(0);
                if rc.last_ore.get(idx).copied().unwrap_or(0) != rem {
                    rc.last_ore[idx] = rem;
                    rc.img.set_pixel(gx, gy, radar_cell_color(map, ore, idx));
                    dirty = true;
                }
            }
        }
        if dirty {
            rc.tex.update(&rc.img);
        }
        rc.tex.clone()
    })
}

/// 画右侧竖栏。
pub fn draw_sidebar(
    obs: Option<&Observation>,
    rules: &Ruleset,
    map: &MapData,
    ore: &[u32],
    cam: &crate::input::Camera,
    viewer: PlayerId,
    spectator: bool,
    // 旁观时显示哪一席的经济（`None` = 列表第一席，仅兼容旧用法）。
    economy_seat: Option<PlayerId>,
    active_tab: usize,
    pending: &[u32],
    lang: Lang,
    font: Option<&Font>,
    sprites: Option<&crate::sprites::Sprites>,
) {
    let sw = screen_width();
    let sh = screen_height();
    let x = sw - SIDEBAR_W;
    panel(x, 0.0, SIDEBAR_W, sh, PANEL, false);

    // 雷达
    let rx = x + (SIDEBAR_W - RADAR) / 2.0;
    let ry = 12.0;
    panel(rx - 4.0, ry - 4.0, RADAR + 8.0, RADAR + 8.0, PANEL_DARK, true);
    draw_rectangle(rx, ry, RADAR, RADAR, c(0x121a14));
    let kx = RADAR / map.w as f32;
    let ky = RADAR / map.h as f32;
    let radar_tex = radar_texture(map, ore);
    // 极小源坐标偏移：让像素中心恰好落在纹素边界时按「右侧/下侧格」取值
    // （与旧逐格矩形后画覆盖前画的归属一致）。
    draw_texture_ex(
        &radar_tex,
        rx,
        ry,
        WHITE,
        DrawTextureParams {
            dest_size: Some(Vec2::new(RADAR, RADAR)),
            source: Some(Rect::new(0.001, -0.001, map.w as f32, map.h as f32)),
            ..Default::default()
        },
    );
    // 旧实现每格矩形宽高为 `k + 0.6`，最右列/最下行会溢出雷达框 1px；
    // 为保持像素等价，用同纹理的边缘 1 列/行补出这 1px 溢出条。
    let last_col = Rect::new((map.w.saturating_sub(1)) as f32, 0.0, 1.0, map.h as f32);
    let last_row = Rect::new(0.0, (map.h.saturating_sub(1)) as f32, map.w as f32, 1.0);
    draw_texture_ex(
        &radar_tex,
        rx + RADAR,
        ry,
        WHITE,
        DrawTextureParams {
            dest_size: Some(Vec2::new(1.0, RADAR)),
            source: Some(last_col),
            ..Default::default()
        },
    );
    draw_texture_ex(
        &radar_tex,
        rx,
        ry + RADAR,
        WHITE,
        DrawTextureParams {
            dest_size: Some(Vec2::new(RADAR, 1.0)),
            source: Some(last_row),
            ..Default::default()
        },
    );
    if map.w > 0 && map.h > 0 {
        draw_texture_ex(
            &radar_tex,
            rx + RADAR,
            ry + RADAR,
            WHITE,
            DrawTextureParams {
                dest_size: Some(Vec2::new(1.0, 1.0)),
                source: Some(Rect::new(
                    (map.w - 1) as f32,
                    (map.h - 1) as f32,
                    1.0,
                    1.0,
                )),
                ..Default::default()
            },
        );
    }
    let (vx0, vy0, vx1, vy1) = cam.view_world_rect((sw, sh));
    draw_rectangle_lines(
        rx + vx0.clamp(0.0, map.w as f32) * kx,
        ry + vy0.clamp(0.0, map.h as f32) * ky,
        ((vx1 - vx0).max(0.0) * kx).min(RADAR),
        ((vy1 - vy0).max(0.0) * ky).min(RADAR),
        1.0,
        Color::new(0.9, 0.93, 0.96, 0.85),
    );
    if let Some(obs) = obs {
        for e in &obs.entities {
            let gx = e.pos_x as f32 / protocol::COORD_SCALE as f32;
            let gy = e.pos_y as f32 / protocol::COORD_SCALE as f32;
            let col = art::c(art::FACTION[e.owner as usize % 8][2]);
            draw_rectangle(rx + gx * kx - 2.0, ry + gy * ky - 2.0, 4.0, 4.0, col);
        }
    }
    draw_rectangle_lines(rx, ry, RADAR, RADAR, 1.0, c(0x5a6470));

    // 页签
    let ty = ry + RADAR + 12.0;
    let tw = (SIDEBAR_W - 16.0) / 4.0;
    let labels = [
        l10n::ui(lang, "build"),
        l10n::ui(lang, "def"),
        l10n::ui(lang, "infantry_tab"),
        l10n::ui(lang, "vehicle_tab"),
    ];
    for (i, label) in labels.iter().enumerate() {
        let tx = x + 8.0 + i as f32 * tw;
        let active = i == active_tab;
        panel(tx, ty, tw - 2.0, 24.0, if active { 0x2a323c } else { PANEL }, !active);
        l10n::text(font, label, tx + 8.0, ty + 17.0, 15.0, c(if active { TEXT } else { TEXT_DIM }));
        if active {
            draw_line(tx + 2.0, ty + 23.0, tx + tw - 4.0, ty + 23.0, 2.0, c(ACCENT));
        }
    }

    // 图标网格（3 列）
    let gx0 = x + 10.0;
    let gy0 = ty + 32.0;
    let mut idx = 0usize;
    let mut produced: Vec<(u32, u64, u64)> = Vec::new();
    for cat in 0..4 {
        if let Some(p) = progress_for(obs, rules, cat) {
            produced.push(p);
        }
    }
    let mut shown = 0usize;
    for (kind, def) in rules.items.iter() {
        if sidebar_tab(def) != active_tab {
            continue;
        }
        shown += 1;
        let col = (idx % 3) as f32;
        let row = (idx / 3) as f32;
        if row >= 4.0 {
            break;
        }
        let cx = gx0 + col * (CELL + GAP);
        let cy = gy0 + row * (CELL + GAP);
        let (enabled, _why) = can_enqueue(lang, obs, rules, viewer, *kind);
        panel(cx, cy, CELL, CELL, if enabled { 0x232a31 } else { 0x141a1e }, true);
        draw_icon(*kind, rules, viewer, cx, cy, CELL, sprites);
        if !enabled && !pending.contains(kind) {
            draw_rectangle(cx + 1.0, cy + 1.0, CELL - 2.0, CELL - 2.0, Color::new(0.04, 0.05, 0.06, 0.58));
        }
        // 悬停：可用 = 强调色边框；不可用 = 红框（配合状态栏原因）
        let (mx, my) = mouse_position();
        if mx >= cx && mx <= cx + CELL && my >= cy && my <= cy + CELL {
            let col = if enabled {
                c(ACCENT)
            } else {
                Color::new(0.75, 0.35, 0.35, 0.9)
            };
            draw_rectangle_lines(cx, cy, CELL, CELL, 2.0, col);
        }
        let ready = pending.contains(kind);
        // 队列角标（单位可多条）——右上角深底 + 数字
        let queued = obs
            .map(|o| o.production.iter().filter(|q| q.item == *kind).count())
            .unwrap_or(0);
        if queued > 0 {
            let txt = format!("{queued}");
            let dim = l10n::measure(font, &txt, 12.0);
            let (bx, by) = (cx + CELL - dim.width - 12.0, cy + 3.0);
            draw_rectangle(bx - 2.0, by, dim.width + 6.0, 14.0, Color::new(0.0, 0.0, 0.0, 0.82));
            l10n::text(font, &txt, bx + 1.0, by + 11.0, 12.0, c(TEXT));
        }
        if ready {
            draw_rectangle_lines(cx + 1.0, cy + 1.0, CELL - 2.0, CELL - 2.0, 2.0, c(0x5ac86e));
        }
        // 名字（左）+ 造价（右）
        let name = l10n::item_short(lang, def);
        let cost = format!("{}", def.cost);
        let nm = l10n::measure(font, name, 11.0);
        let cm = l10n::measure(font, &cost, 11.0);
        draw_rectangle(cx + 1.0, cy + CELL - 30.0, CELL - 2.0, 29.0, c(0x14181c));
        l10n::text(
            font,
            name,
            cx + 3.0,
            cy + CELL - 18.0,
            11.0,
            if enabled || ready { c(TEXT) } else { c(0x5a6470) },
        );
        if ready {
            let label = l10n::ui(lang, "ready_to_place");
            let lm = l10n::measure(font, label, 11.0);
            l10n::text(font, label, cx + CELL - lm.width - 3.0, cy + CELL - 18.0, 11.0, c(0x5ac86e));
        } else {
            let cost_col = if enabled { c(ACCENT) } else { c(0x5a6470) };
            l10n::text(font, &cost, cx + CELL - cm.width - 3.0, cy + CELL - 18.0, 11.0, cost_col);
        }
        let _ = nm;
        if let Some((_item, prog, total)) = produced.iter().find(|(i, _, _)| *i == *kind) {
            let frac = if *total == 0 { 0.0 } else { *prog as f32 / *total as f32 };
            bar(cx + 3.0, cy + CELL - 8.0, CELL - 6.0, 4.0, frac, c(0x5ac86e));
        }
        idx += 1;
    }

    if shown == 0 {
        l10n::text(
            font,
            l10n::ui(lang, "tab_empty"),
            gx0 + 4.0,
            gy0 + 24.0,
            14.0,
            c(TEXT_DIM),
        );
    }

    // 电力 + 资金
    let py = gy0 + 4.0 * (CELL + GAP) + 4.0;
    let eco = obs.map(|o| {
        if spectator {
            pick_spectator_economy(o.spectator_economy.as_deref(), economy_seat)
                .map(|(_, e)| e)
                .unwrap_or((0, 0, 0))
        } else {
            (o.economy.funds, o.economy.power_supply, o.economy.power_demand)
        }
    });
    let (funds, supply, demand) = eco.unwrap_or((0, 0, 0));
    let seat_tag = if spectator {
        economy_seat
            .map(|s| {
                l10n::fmt_lang(lang, "seat_tag", &[&s.to_string()])
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    l10n::text(
        font,
        &format!("{}{}", l10n::ui(lang, "power"), seat_tag),
        x + 12.0,
        py + 12.0,
        13.0,
        c(TEXT_DIM),
    );
    let (frac, pcol_hex, status) = power_status(supply, demand, lang.zh());
    let (bw, by) = (SIDEBAR_W - 24.0, py + 18.0);
    bar(x + 12.0, by, bw, 10.0, frac, c(pcol_hex));
    // 供给有余量时画一条「需求刻度」：条形 = 满供给，刻度左侧 = 已用负载。
    if supply > 0 && demand > 0 && supply > demand {
        let nx = x + 12.0 + bw * (demand as f32 / supply as f32);
        draw_line(nx, by, nx, by + 10.0, 2.0, c(0x0c0e10));
    }
    // 缺电：条形闪红框（RA2 的「power low」手感）。
    if demand > 0 && supply < demand && ((get_time() * 2.0) as i64) % 2 == 0 {
        draw_rectangle_lines(x + 11.0, by - 1.0, bw + 2.0, 12.0, 2.0, c(0xe06a6a));
    }
    l10n::text(font, &format!("{supply} / {demand}"), x + 12.0, py + 42.0, 12.0, c(TEXT_DIM));
    let dim = l10n::measure(font, status, 12.0);
    l10n::text(
        font,
        status,
        x + SIDEBAR_W - 12.0 - dim.width,
        py + 42.0,
        12.0,
        c(pcol_hex),
    );
    l10n::text(
        font,
        &format!("{}{}", l10n::ui(lang, "credits"), seat_tag),
        x + 12.0,
        py + 62.0,
        13.0,
        c(TEXT_DIM),
    );
    l10n::text(font, &format!("{funds}"), x + 12.0, py + 84.0, 22.0, c(ACCENT));
    // 旁观：第 2..N 席经济（第一席已在上面的主块）。
    if spectator {
        if let Some(rows) = obs.and_then(|o| o.spectator_economy.as_ref()) {
            for (i, (seat, e)) in rows.iter().enumerate().skip(1) {
                l10n::text(
                    font,
                    &format!("S{seat}  ${}  {}/{}", e.funds, e.power_supply, e.power_demand),
                    x + 12.0,
                    py + 108.0 + (i - 1) as f32 * 15.0,
                    11.0,
                    c(TEXT_DIM),
                );
            }
        }
    }
}

/// 选中面板里的「维修 / 出售」按钮矩形（按给定屏幕尺寸；仅建筑显示）。
pub fn selection_action_rects_for(
    screen: (f32, f32),
) -> ((f32, f32, f32, f32), (f32, f32, f32, f32)) {
    let py = screen.1 - 194.0; // 与 draw_selection_panel 的 py 保持一致
    let repair = (12.0 + 8.0, py + 100.0, 132.0, 28.0);
    let sell = (12.0 + 148.0, py + 100.0, 132.0, 28.0);
    (repair, sell)
}

/// 选中面板里的「维修 / 出售」按钮矩形（仅建筑显示）。
pub fn selection_action_rects() -> ((f32, f32, f32, f32), (f32, f32, f32, f32)) {
    selection_action_rects_for((screen_width(), screen_height()))
}

/// 左下选中面板矩形（与绘制/命中共用）。
pub fn selection_panel_rect(screen: (f32, f32)) -> (f32, f32, f32, f32) {
    (12.0, screen.1 - 194.0, 292.0, 132.0)
}

/// 左下选中面板。
pub fn draw_selection_panel(
    obs: Option<&Observation>,
    rules: &Ruleset,
    selection: &[u64],
    lang: Lang,
    font: Option<&Font>,
    sprites: Option<&crate::sprites::Sprites>,
) {
    if selection.is_empty() {
        return;
    }
    let (px, py, pw, ph) = selection_panel_rect((screen_width(), screen_height()));
    panel(px, py, pw, ph, PANEL, false);
    let Some(obs) = obs else { return };
    let Some(e) = obs.entities.iter().find(|e| e.id == selection[0]) else {
        return;
    };
    let Some(def) = rules.items.get(&e.kind) else { return };
    panel(px + 8.0, py + 8.0, 76.0, 76.0, PANEL_DARK, true);
    draw_icon(e.kind, rules, e.owner, px + 10.0, py + 10.0, 72.0, sprites);
    l10n::text(font, l10n::item_name(lang, def), px + 94.0, py + 22.0, 15.0, c(TEXT));
    let frac = (e.hp as f32 / def.hp.max(1) as f32).clamp(0.0, 1.0);
    bar(px + 94.0, py + 32.0, 186.0, 10.0, frac, c(0x5ac86e));
    l10n::text(
        font,
        &format!("{} {} / {}", l10n::ui(lang, "hp"), e.hp, def.hp.max(1)),
        px + 94.0,
        py + 56.0,
        12.0,
        c(TEXT_DIM),
    );
    // 建筑：维修 / 出售按钮（己方、已完成）
    let is_building = def.is_structure();
    if is_building && e.owner == obs.you {
        let (rr, sr) = selection_action_rects();
        let repairing = e.repairing;
        panel(rr.0, rr.1, rr.2, rr.3, if repairing { 0x2f4030 } else { 0x203026 }, true);
        draw_rectangle_lines(
            rr.0, rr.1, rr.2, rr.3, 1.5,
            Color::new(0.35, 0.78, 0.45, 0.9),
        );
        let rlabel = l10n::ui(lang, if repairing { "stop_repair" } else { "repair" });
        let rd = l10n::measure(font, rlabel, 14.0);
        l10n::text(font, rlabel, rr.0 + (rr.2 - rd.width) / 2.0, rr.1 + 19.0, 14.0,
            c(if repairing { 0x8ae09a } else { TEXT }));
        panel(sr.0, sr.1, sr.2, sr.3, 0x2a1c1c, true);
        draw_rectangle_lines(
            sr.0, sr.1, sr.2, sr.3, 1.5,
            Color::new(0.78, 0.35, 0.32, 0.9),
        );
        let slabel = l10n::ui(lang, "sell");
        let sd = l10n::measure(font, slabel, 14.0);
        l10n::text(font, slabel, sr.0 + (sr.2 - sd.width) / 2.0, sr.1 + 19.0, 14.0,
            Color::new(0.95, 0.62, 0.55, 0.98));
    }

    if let Some(cv) = e.constructing {
        // 在建（MCV → 建造厂）：进度条 + 百分比（也解释了「刚展开时造不了」）
        let frac = if cv.total == 0 {
            0.0
        } else {
            (cv.progress as f32 / cv.total as f32).clamp(0.0, 1.0)
        };
        let pct = (frac * 100.0).round() as i64;
        l10n::text(
            font,
            &l10n::fmt_lang(lang, "constructing_pct", &[&pct.to_string()]),
            px + 94.0,
            py + 58.0,
            12.0,
            c(0xd8b23a),
        );
        bar(px + 94.0, py + 64.0, 186.0, 6.0, frac, c(0xd8b23a));
    } else if selection.len() > 1 {
        l10n::text(
            font,
            &format!("+{} {}", selection.len() - 1, l10n::ui(lang, "more")),
            px + 94.0,
            py + 74.0,
            12.0,
            c(TEXT_DIM),
        );
    }
}

// ---------------------------------------------------------------------------
// 本地 AI 决策面板（底部左侧；只在本地 AI 代打时显示）
// ---------------------------------------------------------------------------

/// AI 决策摘要缓冲上限（行；左侧栏可滚动，留足历史）。
pub const AI_PANEL_CAP: usize = 512;

/// 左侧决策栏宽度。
pub const AI_PANEL_W: f32 = 340.0;
/// 单行最大显示宽度（半角单位；CJK 按 2 计）。
pub const AI_PANEL_COLS: usize = 48;
/// 行高。
pub const AI_PANEL_LINE_H: f32 = 16.0;

/// 缓冲区旁维护的单调递增淘汰计数（全局行号 = 缓冲内行号 + `ai_dropped`）。
///
/// 兼容 P3 `launcher::pump_ai_stdout` 直接传 `&mut VecDeque<String>` 的现有签名：
/// 以缓冲区地址为键登记淘汰行数/折行行数；新缓冲区从空开始写入时自动归零。
#[derive(Debug, Default, Clone, Copy)]
struct AiDropEntry {
    dropped_lines: u64,
    dropped_rows: u64,
    last_len: usize,
}

fn ai_registry() -> &'static std::sync::Mutex<std::collections::BTreeMap<usize, AiDropEntry>> {
    static REG: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeMap<usize, AiDropEntry>>> =
        std::sync::OnceLock::new();
    REG.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

fn ai_key(buf: &std::collections::VecDeque<String>) -> usize {
    buf as *const std::collections::VecDeque<String> as usize
}

/// 追加一行 AI 摘要（超过上限丢最旧），并累计被淘汰行的全局行号偏移。
///
/// PF11：入队时即按 [`AI_PANEL_COLS`] 折成显示行存入缓冲；缓冲按**显示行**限容。
pub fn push_ai_line(buf: &mut std::collections::VecDeque<String>, line: String) {
    push_ai_line_cols(buf, line, AI_PANEL_COLS);
}

/// 按指定列宽折行并入队（供宽度变化/单测使用）。
pub fn push_ai_line_cols(
    buf: &mut std::collections::VecDeque<String>,
    line: String,
    cols: usize,
) {
    let was_empty = buf.is_empty();
    let wrapped = wrap_for_panel(&line, cols);
    let key = ai_key(buf);
    let mut reg = ai_registry().lock().expect("ai registry");
    let e = reg.entry(key).or_default();
    if was_empty && e.last_len != 0 {
        *e = AiDropEntry::default();
    }
    let mut dropped_now = 0u64;
    for row in wrapped {
        if buf.len() >= AI_PANEL_CAP {
            buf.pop_front();
            dropped_now += 1;
        }
        buf.push_back(row);
    }
    if dropped_now > 0 {
        e.dropped_lines += dropped_now;
        e.dropped_rows += dropped_now;
    }
    e.last_len = buf.len();
}

/// PF11：面板列宽变化时，把已折好的显示行按新列宽整体重折一次。
#[allow(dead_code)]
pub fn rewrap_ai_rows(buf: &mut std::collections::VecDeque<String>, cols: usize) {
    let old: Vec<String> = buf.drain(..).collect();
    let key = ai_key(buf);
    let mut reg = ai_registry().lock().expect("ai registry");
    let e = reg.entry(key).or_default();
    let mut dropped_now = 0u64;
    for row in old {
        for piece in wrap_for_panel(&row, cols) {
            if buf.len() >= AI_PANEL_CAP {
                buf.pop_front();
                dropped_now += 1;
            }
            buf.push_back(piece);
        }
    }
    if dropped_now > 0 {
        e.dropped_lines += dropped_now;
        e.dropped_rows += dropped_now;
    }
    e.last_len = buf.len();
}

/// 该缓冲区已被淘汰的**折行行数**（全局锚点偏移）。空缓冲自动清零。
pub fn ai_dropped_rows(buf: &std::collections::VecDeque<String>) -> u64 {
    let key = ai_key(buf);
    let mut reg = ai_registry().lock().expect("ai registry");
    let e = reg.entry(key).or_default();
    if buf.is_empty() && e.last_len != 0 {
        *e = AiDropEntry::default();
    }
    e.dropped_rows
}

/// 全局视图底部行号 → 缓冲内局部行号（`None` = 跟随最新）。
/// 锚点对应的行已被淘汰时钳到最旧一行（`visible` 起步），不漂移不错位。
pub fn ai_local_view(
    end_global: Option<usize>,
    dropped_rows: u64,
    local_rows: usize,
    visible: usize,
) -> Option<usize> {
    match end_global {
        None => None,
        Some(g) => {
            let rel = g.saturating_sub(dropped_rows as usize);
            if rel >= local_rows {
                None
            } else {
                Some(rel.max(visible.min(local_rows)))
            }
        }
    }
}

/// 缓冲内局部视图底部行号 → 全局行号（`None` 保持跟随最新）。
pub fn ai_global_view(local: Option<usize>, dropped_rows: u64) -> Option<usize> {
    local.map(|l| l + dropped_rows as usize)
}

/// 左侧决策栏高度占屏幕的比例（2/5；不占满整屏，下面留给地图）。
pub const AI_PANEL_H_FRAC: f32 = 0.4;

/// 左侧决策栏矩形（左上角起，占屏幕高度 2/5）。
pub fn ai_panel_rect(sh: f32) -> (f32, f32, f32, f32) {
    let h = (sh * AI_PANEL_H_FRAC).max(160.0).min((sh - 8.0 - 50.0).max(140.0));
    (8.0, 8.0, AI_PANEL_W, h)
}

/// 状态块（`[Q] …`）折行后占几行；`None`/空 = 0。
pub fn ai_panel_status_rows(status: Option<&str>) -> usize {
    match status {
        Some(s) if !s.trim().is_empty() => {
            wrap_for_panel(s.trim_start_matches("[Q] ").trim(), AI_PANEL_COLS).len()
        }
        _ => 0,
    }
}

/// 一屏能显示多少条**历史**（扣掉标题与状态块）。
pub fn ai_panel_visible_rows(sh: f32, status_rows: usize) -> usize {
    let (_, _, _, h) = ai_panel_rect(sh);
    let used = 38.0 + status_rows as f32 * AI_PANEL_LINE_H + if status_rows > 0 { 6.0 } else { 0.0 };
    (((h - used - 10.0) / AI_PANEL_LINE_H).floor() as usize).max(1)
}

/// 显示宽度：ASCII 记 1，CJK/全角记 2。
pub fn display_width(ch: char) -> usize {
    if ch.is_ascii() {
        1
    } else {
        2
    }
}

/// 按显示宽度折行（保留全部信息，不截断）。
pub fn wrap_for_panel(s: &str, cols: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = display_width(ch);
        if w + cw > cols && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            w = 0;
        }
        cur.push(ch);
        w += cw;
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

/// 所有历史行折行后的行数（滚动钳制用）。
/// PF11：缓冲已是折好的显示行，直接取长度（不再每帧重折全部历史）。
pub fn ai_panel_row_count(lines: &std::collections::VecDeque<String>) -> usize {
    lines.len()
}

/// PF11：给定局部视图底部行号，钳制出可见窗口 `(start, end, clamped_local)`。
pub fn ai_visible_window(
    local_rows: usize,
    view_end: Option<usize>,
    visible: usize,
) -> (usize, usize, Option<usize>) {
    let end = match view_end {
        None => local_rows,
        Some(e) => e.min(local_rows).max(visible.min(local_rows)),
    };
    let clamped = if end >= local_rows { None } else { Some(end) };
    (end.saturating_sub(visible), end, clamped)
}

/// 滚轮 → 新的视图底部行号（`None` = 跟随最新）。
///
/// 用**绝对行号锚点**而不是「距底行数」：往上翻历史时新消息继续追加，
/// 视图钉在原地不漂移；只有翻回最底才恢复 `None`（跟随最新）。
/// 正滚轮（`wheel > 0`）= 往上看更早的消息。
pub fn ai_view_end(
    current: Option<usize>,
    wheel: f32,
    total_rows: usize,
    visible: usize,
) -> Option<usize> {
    if total_rows <= visible {
        return None; // 不足一屏，没有历史可翻
    }
    let cur = current.unwrap_or(total_rows);
    if wheel > 0.0 {
        Some(cur.saturating_sub(3).max(visible).min(total_rows))
    } else if wheel < 0.0 {
        let next = cur.saturating_add(3);
        if next >= total_rows {
            None
        } else {
            Some(next.max(visible))
        }
    } else {
        current.map(|e| e.max(visible).min(total_rows))
    }
}

/// PgUp / PgDn 翻页（`dir > 0` = 往上看更早，`< 0` = 往下）。返回新的视图底部行号。
pub fn ai_view_page(
    current: Option<usize>,
    dir: i32,
    total_rows: usize,
    visible: usize,
) -> Option<usize> {
    if total_rows <= visible {
        return None;
    }
    let cur = current.unwrap_or(total_rows);
    let next = if dir > 0 {
        cur.saturating_sub(visible)
    } else {
        cur.saturating_add(visible)
    };
    if next >= total_rows {
        None
    } else {
        Some(next.max(visible))
    }
}

/// 面板状态（隐藏 / 正常 / 掉线）。
#[allow(dead_code)]
pub enum AiPanelState<'a> {
    Hidden,
    Live(&'a std::collections::VecDeque<String>),
    Dead {
        lines: &'a std::collections::VecDeque<String>,
        reason: &'a str,
    },
}

/// 终局该播哪个胜负音：观战时看「正在看的那一席」，别拿别人的胜利当自己的。
///
/// 旧行为：观战只要 `Outcome::Winner` 就播 victory —— AI 掉线判负时也在播「胜利」。
pub fn end_sound(
    end: &engine::EndState,
    slot: PlayerId,
    spectator: bool,
    watched: Option<PlayerId>,
) -> Option<engine::Verdict> {
    if !spectator {
        return end.detail.get(&slot).map(|r| r.verdict);
    }
    let watched = watched?;
    end.detail.get(&watched).map(|r| r.verdict)
}

/// 对局已结束时抑制「掉线」横幅（宿主主动关 socket 不是 AI 掉线）。
pub fn panel_dead(dead: Option<&str>, finished: bool) -> Option<&str> {
    if finished {
        None
    } else {
        dead
    }
}

/// 由「开关 + 缓冲 + 掉线原因」推导面板状态（纯函数，便于单测）。
#[allow(dead_code)]
pub fn ai_panel_state<'a>(
    lines: &'a std::collections::VecDeque<String>,
    dead: Option<&'a str>,
    enabled: bool,
) -> AiPanelState<'a> {
    if !enabled {
        return AiPanelState::Hidden;
    }
    match dead {
        Some(reason) => AiPanelState::Dead { lines, reason },
        None => AiPanelState::Live(lines),
    }
}

/// 画左侧 AI 决策栏；返回钳制后的滚动位置（调用方存回去）。
///
/// `scroll_from_bottom` = 0 跟随最新；> 0 表示往上翻了多少行（历史）。
///
/// PF11 兼容包装：传整块缓冲（历史行会在调用内折行）。帧循环改走
/// [`draw_ai_panel_window`]，在锁内只拷可见窗口。
#[allow(dead_code)]
pub fn draw_ai_panel(
    state: AiPanelState<'_>,
    status: Option<&str>,
    view_end: Option<usize>,
    lang: Lang,
    font: Option<&Font>,
) -> Option<usize> {
    let (lines, dead) = match state {
        AiPanelState::Hidden => return view_end,
        AiPanelState::Live(l) => (l, None),
        AiPanelState::Dead { lines, reason } => (lines, Some(reason)),
    };
    let visible = ai_panel_visible_rows(screen_height(), ai_panel_status_rows(status));
    let rows: Vec<String> = lines
        .iter()
        .flat_map(|l| wrap_for_panel(l, AI_PANEL_COLS))
        .collect();
    let local_total = rows.len();
    let (start, end, clamped) = ai_visible_window(local_total, view_end, visible);
    let window: Vec<String> = rows[start..end].to_vec();
    draw_ai_panel_window(
        &window,
        local_total,
        clamped,
        end,
        dead,
        status,
        lang,
        font,
    );
    clamped
}

/// PF11：绘制已折好、且调用方已拷出的可见窗口（不再重折历史行）。
#[allow(clippy::too_many_arguments)]
pub fn draw_ai_panel_window(
    window: &[String],
    total_rows: usize,
    clamped: Option<usize>,
    end_row: usize,
    dead: Option<&str>,
    status: Option<&str>,
    lang: Lang,
    font: Option<&Font>,
) {
    let sh = screen_height();
    let (x, y, w, h) = ai_panel_rect(sh);
    // 半透明底：能透出后面的地图，又压得住文字（不抢视野）。
    draw_rectangle(x, y, w, h, Color::new(0.043, 0.059, 0.071, 0.72));
    draw_rectangle_lines(x, y, w, h, 1.0, c(EDGE_DARK));
    l10n::text(font, l10n::ui(lang, "ai_panel"), x + 10.0, y + 20.0, 13.0, c(ACCENT));

    // 「AI 当前状态」固定块：观战席位拿不到参赛方的生产队列，这行由 Bot 自己发来。
    let status_rows: Vec<String> = status
        .filter(|s| !s.trim().is_empty())
        .map(|s| wrap_for_panel(s.trim_start_matches("[Q] ").trim(), AI_PANEL_COLS))
        .unwrap_or_default();
    let mut sy = y + 38.0;
    for row in &status_rows {
        l10n::text(font, row, x + 10.0, sy, 12.0, c(TEXT));
        sy += AI_PANEL_LINE_H;
    }
    if !status_rows.is_empty() {
        draw_line(x + 10.0, sy + 2.0, x + w - 10.0, sy + 2.0, 1.0, c(EDGE_DARK));
        sy += 6.0;
    }

    let visible = ai_panel_visible_rows(sh, status_rows.len());
    let len = total_rows;

    let (tag, tag_col) = if clamped.is_none() {
        (l10n::ui(lang, "ai_panel_latest"), 0x8ae09a)
    } else {
        (l10n::ui(lang, "ai_panel_hist"), ACCENT)
    };
    let tag_dim = l10n::measure(font, tag, 11.5);
    l10n::text(
        font,
        tag,
        x + w - 10.0 - tag_dim.width,
        y + 20.0,
        11.5,
        c(tag_col),
    );

    let mut ty = sy;
    if len == 0 {
        l10n::text(
            font,
            l10n::ui(lang, "ai_panel_empty"),
            x + 10.0,
            ty,
            12.0,
            c(TEXT_DIM),
        );
    }
    for row in window {
        l10n::text(font, row, x + 10.0, ty, 12.0, c(TEXT_DIM));
        ty += AI_PANEL_LINE_H;
    }

    if len > visible {
        let hint = l10n::ui(lang, "ai_panel_scroll_hint");
        l10n::text(font, hint, x + 10.0, y + h - 8.0, 11.0, c(0x5a6470));
        // 细滚动条（右缘）：滑块位置 = 当前视图在历史中的比例。
        let track_y = y + 30.0 + status_rows.len() as f32 * AI_PANEL_LINE_H;
        let track_h = h - 58.0;
        let frac = (end_row as f32 / len as f32).clamp(0.0, 1.0);
        let thumb_h = (track_h * visible as f32 / len as f32).max(12.0);
        let thumb_y = track_y + (track_h - thumb_h) * frac;
        draw_rectangle(x + w - 6.0, track_y, 3.0, track_h, Color::new(1.0, 1.0, 1.0, 0.06));
        draw_rectangle(x + w - 6.0, thumb_y, 3.0, thumb_h, Color::new(0.85, 0.70, 0.23, 0.55));
    }
    if let Some(reason) = dead {
        let txt = wrap_for_panel(
            &l10n::fmt_lang(lang, "check_error_suffix", &[l10n::ui(lang, "ai_dead"), reason]),
            AI_PANEL_COLS,
        )
        .join(" ");
        l10n::text(font, &txt, x + 10.0, y + h - 24.0, 12.0, c(0xe06a6a));
    }
}

/// 底部消息条（EVA 文本）。
pub fn draw_message_bar(text: &str, lang: Lang, font: Option<&Font>) {
    let sw = screen_width();
    let sh = screen_height();
    let w = sw - SIDEBAR_W - 24.0;
    panel(12.0, sh - 42.0, w, 30.0, 0x0e1114, true);
    let shown = if text.is_empty() { l10n::ui(lang, "ready") } else { text };
    l10n::text(font, shown, 20.0, sh - 21.0, 15.0, c(0xa8d8b0));
}

/// 指针处的**悬停语义**：`(敌方实体, 己方实体)`。
fn hover_kinds(obs: Option<&Observation>, rules: &Ruleset, ui: &crate::input::UiState) -> (bool, bool) {
    let mut enemy = false;
    let mut own = false;
    let (mx, my) = mouse_position();
    if let Some(obs) = obs {
        let at = crate::input::screen_to_grid(&ui.camera, (screen_width(), screen_height()), mx, my);
        for e in &obs.entities {
            let def = rules.items.get(&e.kind);
            let (fw, fh) = def
                .map(|d| (d.footprint.0 as f32, d.footprint.1 as f32))
                .unwrap_or((1.0, 1.0));
            let gx = e.pos_x as f32 / protocol::COORD_SCALE as f32;
            let gy = e.pos_y as f32 / protocol::COORD_SCALE as f32;
            if (at.x as f32) >= gx
                && (at.x as f32) < gx + fw
                && (at.y as f32) >= gy
                && (at.y as f32) < gy + fh
            {
                if e.owner == ui.slot {
                    own = true;
                } else {
                    enemy = true;
                }
            }
        }
    }
    (enemy, own)
}

/// 指针所在的世界格。
fn hovered_cell(ui: &crate::input::UiState) -> protocol::GridPos {
    let (mx, my) = mouse_position();
    crate::input::screen_to_grid(&ui.camera, (screen_width(), screen_height()), mx, my)
}

/// 指针下这一格**还有矿**（当前矿量缓存 = 观察面全量帧 + 空帧沿用）。
fn hover_ore(map: &MapData, ore: &[u32], ui: &crate::input::UiState) -> bool {
    let at = hovered_cell(ui);
    if at.x < 0 || at.y < 0 || at.x as u32 >= map.w || at.y as u32 >= map.h {
        return false;
    }
    ore.get(at.y as usize * map.w as usize + at.x as usize).copied().unwrap_or(0) > 0
}

/// 当前选择集里有矿车（`MineOre` 能力）。
fn selection_has_miner(obs: Option<&Observation>, rules: &Ruleset, ui: &crate::input::UiState) -> bool {
    let Some(obs) = obs else { return false };
    ui.selection.iter().any(|id| {
        obs.entities
            .iter()
            .find(|e| e.id == *id)
            .and_then(|e| rules.items.get(&e.kind))
            .map(|d| d.mine_ore.is_some())
            .unwrap_or(false)
    })
}

/// HUD 面板集合（命中判定唯一口径；与绘制共用布局常量）。
#[derive(Debug, Clone, PartialEq)]
pub struct HudLayout {
    /// 左下选中面板（有选中时显示；纯函数默认按显示处理）。
    pub selection_panel: bool,
    /// 左侧 AI 决策栏（仅本地 AI 模式 `Some`）。
    pub ai_panel: Option<(f32, f32, f32, f32)>,
    /// 设置面板打开（模态）。
    pub settings_open: bool,
    /// 地图宽/高（供 HUD 雷达点击换算）。
    pub map_w: u32,
    pub map_h: u32,
    /// 屏幕尺寸（纯函数布局用；与 `hud_hit` 的 screen 参数一致）。
    pub screen: (f32, f32),
    /// PF10：当前页签图标矩形（每帧只算一次，点击判定多次复用）。
    pub icon_rects: Vec<(u32, (f32, f32, f32, f32))>,
}

impl Default for HudLayout {
    fn default() -> Self {
        HudLayout {
            selection_panel: true,
            ai_panel: None,
            settings_open: false,
            map_w: 64,
            map_h: 64,
            screen: (1280.0, 720.0),
            icon_rects: Vec::new(),
        }
    }
}

fn rect_contains(r: (f32, f32, f32, f32), mouse: (f32, f32)) -> bool {
    mouse.0 >= r.0 && mouse.0 < r.0 + r.2 && mouse.1 >= r.1 && mouse.1 < r.1 + r.3
}

/// 指针是否在任一 HUD 面板上（侧栏、选中面板、AI 面板、设置面板）。
pub fn hud_hit(screen: (f32, f32), mouse: (f32, f32), layout: &HudLayout) -> bool {
    let sidebar = (screen.0 - SIDEBAR_W, 0.0, SIDEBAR_W, screen.1);
    if rect_contains(sidebar, mouse) {
        return true;
    }
    if layout.selection_panel && rect_contains(selection_panel_rect(screen), mouse) {
        return true;
    }
    if let Some(r) = layout.ai_panel {
        if rect_contains(r, mouse) {
            return true;
        }
    }
    if layout.settings_open && rect_contains(settings_panel_rect_for(screen), mouse) {
        return true;
    }
    false
}

/// 指针是否在 UI（侧栏 / 选中面板 / 设置面板 / AI 面板）上——那时显示普通箭头。
fn over_ui(ui: &crate::input::UiState) -> bool {
    if ui.settings_open {
        return true;
    }
    let screen = (screen_width(), screen_height());
    let layout = HudLayout {
        selection_panel: !ui.selection.is_empty(),
        ai_panel: None,
        settings_open: false,
        map_w: 64,
        map_h: 64,
        screen,
        icon_rects: Vec::new(),
    };
    hud_hit(screen, mouse_position(), &layout)
}

/// 箭头光标多边形（相对箭尖，y 向下）：经典指针 + 尾部缺口。
const ARROW: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.0, 18.0),
    (4.6, 13.8),
    (8.2, 20.6),
    (11.4, 19.2),
    (7.8, 12.6),
    (13.2, 12.6),
];

fn draw_arrow(x: f32, y: f32, fill: Color) {
    let dark = Color::new(0.03, 0.04, 0.05, 0.95);
    let p: Vec<Vec2> = ARROW.iter().map(|(dx, dy)| Vec2::new(x + dx, y + dy)).collect();
    // 描边：每条边先画粗黑线（先描后填，边缘干净）
    for i in 0..p.len() {
        let j = (i + 1) % p.len();
        draw_line(p[i].x, p[i].y, p[j].x, p[j].y, 2.4, dark);
    }
    for i in 1..p.len() - 1 {
        draw_triangle(p[0], p[i], p[i + 1], fill);
    }
    // 箭尖高光（1px 白线沿左边），90 年代像素光标的手感
    draw_line(x, y, x, y + 17.0, 1.0, Color::new(1.0, 1.0, 1.0, 0.28));
}

/// 圆形靶心光标（外圈 + 四向刻线 + 中心圆点 + 高光）。
/// `ring` = 主色：**红** = 可攻击、**绿** = 可移动（同一套形状，色分语义）。
fn draw_reticle(x: f32, y: f32, ring: Color) {
    let dark = Color::new(0.03, 0.04, 0.05, 0.95);
    draw_circle_lines(x, y, 12.0, 3.2, dark);
    draw_circle_lines(x, y, 12.0, 1.7, ring);
    for (dx, dy) in [(1.0f32, 0.0f32), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
        let (ax, ay) = (x + dx * 9.0, y + dy * 9.0);
        let (bx, by) = (x + dx * 18.0, y + dy * 18.0);
        draw_line(ax, ay, bx, by, 2.8, dark);
        draw_line(ax, ay, bx, by, 1.4, ring);
    }
    // 中心点（带深色描边 + 一点高光）
    draw_circle(x, y, 4.8, dark);
    draw_circle(x, y, 3.5, ring);
    draw_circle(
        x - 1.1,
        y - 1.3,
        1.15,
        Color::new(
            (1.0 + ring.r) * 0.5,
            (1.0 + ring.g) * 0.5,
            (1.0 + ring.b) * 0.5,
            0.95,
        ),
    );
}

/// RA 风格**自绘光标**（系统光标已由 `show_mouse(false)` 隐藏）：
/// 空/选择 = 白箭头；有选择点地 = **绿色靶心**（移动）；悬停敌方 = **红色靶心**
/// （攻击）；放置模式 = 黄色箭头（放置）。
pub fn draw_custom_cursor(
    obs: Option<&Observation>,
    rules: &Ruleset,
    map: &MapData,
    ore: &[u32],
    ui: &crate::input::UiState,
) {
    let (mx, my) = mouse_position();
    if mx <= 0.5 && my <= 0.5 {
        return;
    }
    let (enemy, _own) = hover_kinds(obs, rules, ui);
    let ui_hover = over_ui(ui);
    let placing = ui.placing.is_some();
    let attack = enemy && !ui.spectator && !placing && !ui.selection.is_empty() && !ui_hover;
    let move_ready = !ui.spectator && !placing && !ui.selection.is_empty() && !ui_hover;
    // 矿车 + 指向有矿的格 → 「去这里采矿」（琥珀色靶心）
    let mine = move_ready && !enemy && selection_has_miner(obs, rules, ui) && hover_ore(map, ore, ui);
    if attack {
        draw_reticle(mx, my, Color::new(0.94, 0.22, 0.22, 0.98));
    } else if mine {
        draw_reticle(mx, my, Color::new(0.96, 0.72, 0.24, 0.98));
    } else if ui_hover {
        draw_arrow(mx, my, Color::new(0.86, 0.9, 0.95, 0.95));
    } else if placing {
        // 放置：黄色箭头 + 底部小方块（点位提示）
        draw_arrow(mx, my, Color::new(0.95, 0.84, 0.24, 0.98));
        draw_rectangle_lines(mx + 14.0, my + 22.0, 10.0, 10.0, 1.6, Color::new(0.95, 0.84, 0.24, 0.9));
    } else if move_ready {
        // 移动：绿色靶心（与攻击靶心同形状，绿 = 可移动 / 红 = 可攻击）
        draw_reticle(mx, my, Color::new(0.26, 0.88, 0.42, 0.98));
    } else {
        draw_arrow(mx, my, Color::new(0.86, 0.9, 0.95, 0.95));
    }
}

// ---- 设置面板（游戏速度）--------------------------------------------------

/// 可选的游戏倍速（千分比）：0.5× / 1× / 1.5× / 2× / 3×。
pub const SPEED_STEPS: [u64; 5] = [500, 1000, 1500, 2000, 3000];

/// 侧栏底部「设置」按钮矩形（按给定屏幕尺寸）。
pub fn settings_button_rect_for(screen: (f32, f32)) -> (f32, f32, f32, f32) {
    let (sw, sh) = screen;
    (sw - SIDEBAR_W + 12.0, sh - 46.0, SIDEBAR_W - 24.0, 28.0)
}

/// 侧栏底部「设置」按钮矩形。
pub fn settings_button_rect() -> (f32, f32, f32, f32) {
    settings_button_rect_for((screen_width(), screen_height()))
}

/// 设置面板矩形（按给定屏幕尺寸；纯函数便于命中判定单测）。
pub fn settings_panel_rect_for(screen: (f32, f32)) -> (f32, f32, f32, f32) {
    let (sw, sh) = screen;
    let (w, h) = (400.0f32, 340.0f32);
    ((sw - SIDEBAR_W - w) / 2.0, (sh - h) / 2.0, w, h)
}

/// 设置面板矩形（居中于游戏区，不压侧栏）。
pub fn settings_panel_rect() -> (f32, f32, f32, f32) {
    settings_panel_rect_for((screen_width(), screen_height()))
}

/// 设置面板页签（按给定屏幕尺寸）：`(页号, 矩形)`（0 = 游戏 / 1 = 音频）。
pub fn settings_tab_rects_for(screen: (f32, f32)) -> [(usize, (f32, f32, f32, f32)); 2] {
    let (px, py, _pw, _ph) = settings_panel_rect_for(screen);
    [
        (0, (px + 16.0, py + 12.0, 88.0, 28.0)),
        (1, (px + 110.0, py + 12.0, 88.0, 28.0)),
    ]
}

/// 设置面板页签：`(页号, 矩形)`（0 = 游戏 / 1 = 音频）。
pub fn settings_tab_rects() -> [(usize, (f32, f32, f32, f32)); 2] {
    settings_tab_rects_for((screen_width(), screen_height()))
}

/// 倍速按钮矩形（按给定屏幕尺寸；与绘制共用同一套布局）。
pub fn speed_button_rects_for(screen: (f32, f32)) -> [(u64, (f32, f32, f32, f32)); 5] {
    let (px, py, pw, _ph) = settings_panel_rect_for(screen);
    let bw = (pw - 32.0 - 4.0 * 8.0) / 5.0;
    let mut out = [(0u64, (0.0, 0.0, 0.0, 0.0)); 5];
    for (i, p) in SPEED_STEPS.iter().enumerate() {
        let bx = px + 16.0 + i as f32 * (bw + 8.0);
        out[i] = (*p, (bx, py + 92.0, bw, 40.0));
    }
    out
}

/// 倍速按钮矩形（与绘制共用同一套布局）。
pub fn speed_button_rects() -> [(u64, (f32, f32, f32, f32)); 5] {
    speed_button_rects_for((screen_width(), screen_height()))
}

fn speed_label(permille: u64) -> String {
    if permille % 1000 == 0 {
        format!("{}×", permille / 1000)
    } else {
        format!("{:.1}×", permille as f64 / 1000.0)
    }
}

/// 缩放档位（像素 / 格）：远 / 标准 / 近 / 很近。
pub const ZOOM_STEPS: [f32; 4] = [32.0, 48.0, 64.0, 80.0];

fn zoom_label(i: usize, zh: bool) -> &'static str {
    let lang = Lang::from_zh(zh);
    match i {
        0 => l10n::ui(lang, "zoom_far"),
        1 => l10n::ui(lang, "zoom_std"),
        2 => l10n::ui(lang, "zoom_near"),
        3 => l10n::ui(lang, "zoom_close"),
        _ => l10n::ui(lang, "zoom_close"),
    }
}

/// 缩放按钮矩形（按给定屏幕尺寸；与绘制共用）。
pub fn zoom_button_rects_for(screen: (f32, f32)) -> [(f32, (f32, f32, f32, f32)); 4] {
    let (px, py, _pw, _ph) = settings_panel_rect_for(screen);
    let mut out = [(0.0f32, (0.0, 0.0, 0.0, 0.0)); 4];
    for (i, z) in ZOOM_STEPS.iter().enumerate() {
        out[i] = (*z, (px + 16.0 + i as f32 * 92.0, py + 176.0, 84.0, 40.0));
    }
    out
}

/// 缩放按钮矩形（与绘制共用）。
pub fn zoom_button_rects() -> [(f32, (f32, f32, f32, f32)); 4] {
    zoom_button_rects_for((screen_width(), screen_height()))
}

/// 设置面板里的「退出游戏」按钮矩形（按给定屏幕尺寸；二次确认才真的退）。
pub fn quit_button_rect_for(screen: (f32, f32)) -> (f32, f32, f32, f32) {
    let (px, py, _pw, _ph) = settings_panel_rect_for(screen);
    (px + 16.0, py + 262.0, 240.0, 36.0)
}

/// 设置面板里的「退出游戏」按钮矩形（二次确认才真的退）。
pub fn quit_button_rect() -> (f32, f32, f32, f32) {
    quit_button_rect_for((screen_width(), screen_height()))
}

/// 音频页三个开关（按给定屏幕尺寸）：`(序号, 矩形)`（0 总音效 / 1 建造音 / 2 EVA 播报）。
pub fn audio_toggle_rects_for(screen: (f32, f32)) -> [(usize, (f32, f32, f32, f32)); 3] {
    let (px, py, _pw, _ph) = settings_panel_rect_for(screen);
    let x = px + 268.0;
    [
        (0, (x, py + 64.0, 116.0, 30.0)),
        (1, (x, py + 116.0, 116.0, 30.0)),
        (2, (x, py + 168.0, 116.0, 30.0)),
    ]
}

/// 音频页三个开关：`(序号, 矩形)`（0 总音效 / 1 建造音 / 2 EVA 播报）。
pub fn audio_toggle_rects() -> [(usize, (f32, f32, f32, f32)); 3] {
    audio_toggle_rects_for((screen_width(), screen_height()))
}

/// 侧栏底部「设置 / 游戏速度」按钮。
pub fn draw_settings_button(open: bool, lang: Lang, font: Option<&Font>) {
    let (x, y, w, h) = settings_button_rect();
    panel(x, y, w, h, if open { 0x2a323c } else { PANEL }, !open);
    let label = l10n::ui(lang, "settings_button");
    let dim = l10n::measure(font, label, 13.0);
    l10n::text(
        font,
        label,
        x + (w - dim.width) / 2.0,
        y + 19.0,
        13.0,
        c(if open { ACCENT } else { TEXT }),
    );
}

fn toggle_button(
    font: Option<&Font>,
    r: (f32, f32, f32, f32),
    on: bool,
    lang: Lang,
    mx: f32,
    my: f32,
) {
    let hot = mx >= r.0 && mx <= r.0 + r.2 && my >= r.1 && my <= r.1 + r.3;
    let fill = if on {
        0x33403a
    } else if hot {
        0x222a31
    } else {
        0x1b2126
    };
    panel(r.0, r.1, r.2, r.3, fill, !on);
    let label = l10n::ui(lang, if on { "on" } else { "off" });
    let dim = l10n::measure(font, label, 15.0);
    l10n::text(
        font,
        label,
        r.0 + (r.2 - dim.width) / 2.0,
        r.1 + 21.0,
        15.0,
        c(if on { 0x8ae09a } else { TEXT_DIM }),
    );
    if on {
        draw_rectangle_lines(r.0, r.1, r.2, r.3, 2.0, c(0x5ac86e));
    }
}

/// 设置面板：页签（游戏 / 音频）+ 对应页内容 + 退出游戏。
pub fn draw_settings_panel(ui: &crate::input::UiState, lang: Lang, font: Option<&Font>) {
    if !ui.settings_open {
        return;
    }
    let (px, py, pw, ph) = settings_panel_rect();
    draw_rectangle(
        0.0,
        0.0,
        screen_width(),
        screen_height(),
        Color::new(0.0, 0.0, 0.0, 0.42),
    );
    panel(px, py, pw, ph, PANEL, false);
    draw_rectangle_lines(px, py, pw, ph, 2.0, c(EDGE_LIGHT));
    let (mx, my) = mouse_position();

    // 页签
    for (i, (px_, py_, pw_, ph_)) in settings_tab_rects().iter().map(|(i, r)| (*i, *r)).collect::<Vec<_>>() {
        let active = ui.settings_page == i;
        panel(px_, py_, pw_, ph_, if active { 0x2a323c } else { 0x14181c }, !active);
        let label = l10n::ui(lang, if i == 0 { "tab_game" } else { "tab_audio" });
        let dim = l10n::measure(font, label, 15.0);
        l10n::text(
            font,
            label,
            px_ + (pw_ - dim.width) / 2.0,
            py_ + 19.0,
            15.0,
            c(if active { TEXT } else { TEXT_DIM }),
        );
        if active {
            draw_line(px_ + 4.0, py_ + ph_ - 1.0, px_ + pw_ - 4.0, py_ + ph_ - 1.0, 2.0, c(ACCENT));
        }
    }

    if ui.settings_page == 0 {
        // ---- 游戏页 ----
        l10n::text(
            font,
            l10n::ui(lang, "game_speed"),
            px + 16.0,
            py + 62.0,
            15.0,
            c(TEXT_DIM),
        );
        for (permille, (bx, by, bw, bh)) in speed_button_rects() {
            let active = permille == ui.speed_permille;
            let hot = mx >= bx && mx <= bx + bw && my >= by && my <= by + bh;
            panel(
                bx,
                by,
                bw,
                bh,
                if active { 0x33403a } else if hot { 0x222a31 } else { 0x1b2126 },
                !active,
            );
            let label = speed_label(permille);
            let dim = l10n::measure(font, &label, 17.0);
            l10n::text(
                font,
                &label,
                bx + (bw - dim.width) / 2.0,
                by + 26.0,
                17.0,
                c(if active { 0x8ae09a } else { TEXT }),
            );
            if active {
                draw_rectangle_lines(bx, by, bw, bh, 2.0, c(0x5ac86e));
            }
        }
        // 缩放行（滚轮缩放已关闭，统一在这里调）
        l10n::text(
            font,
            l10n::ui(lang, "zoom"),
            px + 16.0,
            py + 150.0,
            15.0,
            c(TEXT_DIM),
        );
        for (i, (z, (bx, by, bw, bh))) in zoom_button_rects().into_iter().enumerate() {
            let active = (ui.camera.zoom - z).abs() < 1.0;
            let hot = mx >= bx && mx <= bx + bw && my >= by && my <= by + bh;
            panel(
                bx,
                by,
                bw,
                bh,
                if active { 0x33403a } else if hot { 0x222a31 } else { 0x1b2126 },
                !active,
            );
            let label = zoom_label(i, lang.zh());
            let dim = l10n::measure(font, label, 15.0);
            l10n::text(
                font,
                label,
                bx + (bw - dim.width) / 2.0,
                by + 26.0,
                15.0,
                c(if active { 0x8ae09a } else { TEXT }),
            );
            if active {
                draw_rectangle_lines(bx, by, bw, bh, 2.0, c(0x5ac86e));
            }
        }
        let hint = l10n::ui(lang, "speed_hint_ui");
        l10n::text(font, hint, px + 16.0, py + 240.0, 12.5, c(TEXT_DIM));

        // 退出游戏（二次确认，防误触）
        let (qx, qy, qw, qh) = quit_button_rect();
        draw_rectangle(qx, qy, qw, qh, c(if ui.quit_armed { 0x4a2626 } else { 0x241a1a }));
        draw_rectangle_lines(
            qx,
            qy,
            qw,
            qh,
            if ui.quit_armed { 2.0 } else { 1.0 },
            Color::new(0.75, 0.35, 0.35, 0.95),
        );
        let qlabel = l10n::ui(lang, if ui.quit_armed { "quit_confirm" } else { "quit_game" });
        let qdim = l10n::measure(font, qlabel, 16.0);
        l10n::text(
            font,
            qlabel,
            qx + (qw - qdim.width) / 2.0,
            qy + 25.0,
            16.0,
            Color::new(0.95, 0.55, 0.55, 0.98),
        );
    } else {
        // ---- 音频页 ----
        let rows = [
            (l10n::ui(lang, "master_sfx"), ui.audio_master),
            (l10n::ui(lang, "build_sfx"), ui.audio_build),
            (l10n::ui(lang, "eva_voice"), ui.audio_eva),
        ];
        for (i, (label, on)) in rows.iter().enumerate() {
            let y = py + 64.0 + i as f32 * 52.0;
            l10n::text(font, label, px + 16.0, y + 21.0, 15.0, c(TEXT));
            if let Some((_, r)) = audio_toggle_rects().into_iter().find(|(k, _)| *k == i) {
                toggle_button(font, r, *on, lang, mx, my);
            }
        }
        let hint = l10n::ui(lang, "audio_hint");
        l10n::text(font, hint, px + 16.0, py + 232.0, 12.5, c(TEXT_DIM));
    }

    let close = l10n::ui(lang, "settings_close_hint");
    l10n::text(font, close, px + 16.0, py + ph - 14.0, 12.5, c(TEXT_DIM));
}

// ---- 命中测试（输入层用；与绘制共用同一套布局常量）----------------------

pub fn tab_rects_for(screen: (f32, f32)) -> [(f32, f32, f32, f32); 4] {
    let x = screen.0 - SIDEBAR_W;
    let ty = 12.0 + RADAR + 12.0;
    let tw = (SIDEBAR_W - 16.0) / 4.0;
    [
        (x + 8.0, ty, tw - 2.0, 24.0),
        (x + 8.0 + tw, ty, tw - 2.0, 24.0),
        (x + 8.0 + 2.0 * tw, ty, tw - 2.0, 24.0),
        (x + 8.0 + 3.0 * tw, ty, tw - 2.0, 24.0),
    ]
}

#[allow(dead_code)]
pub fn tab_rects() -> [(f32, f32, f32, f32); 4] {
    tab_rects_for((screen_width(), screen_height()))
}

pub fn radar_rect_for(screen: (f32, f32)) -> (f32, f32, f32, f32) {
    let x = screen.0 - SIDEBAR_W;
    (x + (SIDEBAR_W - RADAR) / 2.0, 12.0, RADAR, RADAR)
}

#[allow(dead_code)]
pub fn radar_rect() -> (f32, f32, f32, f32) {
    radar_rect_for((screen_width(), screen_height()))
}

pub fn icon_rects_for(
    screen: (f32, f32),
    rules: &Ruleset,
    active_tab: usize,
) -> Vec<(u32, (f32, f32, f32, f32))> {
    let x = screen.0 - SIDEBAR_W;
    let gy0 = 12.0 + RADAR + 12.0 + 32.0;
    let mut out = Vec::new();
    let mut idx = 0usize;
    for (kind, def) in rules.items.iter() {
        if sidebar_tab(def) != active_tab {
            continue;
        }
        let col = (idx % 3) as f32;
        let row = (idx / 3) as f32;
        if row >= 4.0 {
            break;
        }
        out.push((*kind, (x + 10.0 + col * (CELL + GAP), gy0 + row * (CELL + GAP), CELL, CELL)));
        idx += 1;
    }
    out
}

#[allow(dead_code)]
pub fn icon_rects(rules: &Ruleset, active_tab: usize) -> Vec<(u32, (f32, f32, f32, f32))> {
    icon_rects_for((screen_width(), screen_height()), rules, active_tab)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ruleset::ItemDef;

    // ---- 本地 AI 决策面板（Task 6）--------------------------------------

    #[test]
    fn test_pick_spectator_economy_prefers_watched_seat() {
        let rows = vec![
            (0u8, protocol::EconomySummary { funds: 9000, power_supply: 100, power_demand: 40 }),
            (1u8, protocol::EconomySummary { funds: 1234, power_supply: 50, power_demand: 10 }),
        ];
        assert_eq!(
            pick_spectator_economy(Some(&rows), Some(1)),
            Some((1, (1234, 50, 10)))
        );
        // 未指定席位：退回第一席（旧行为）
        assert_eq!(
            pick_spectator_economy(Some(&rows), None),
            Some((0, (9000, 100, 40)))
        );
        // 指定的席位不在列表里：退回第一席
        assert_eq!(
            pick_spectator_economy(Some(&rows), Some(7)),
            Some((0, (9000, 100, 40)))
        );
        assert_eq!(pick_spectator_economy(None, Some(1)), None);
    }

    #[test]
    fn test_panel_dead_is_suppressed_after_finish() {
        assert_eq!(panel_dead(Some("进程已退出"), true), None);
        assert_eq!(panel_dead(Some("进程已退出"), false), Some("进程已退出"));
        assert_eq!(panel_dead(None, false), None);
    }

    #[test]
    fn test_push_ai_line_caps_at_panel_cap() {
        let mut b = std::collections::VecDeque::new();
        for i in 0..(AI_PANEL_CAP + 10) {
            push_ai_line(&mut b, format!("{i}"));
        }
        assert_eq!(b.len(), AI_PANEL_CAP);
        assert_eq!(b.front().unwrap(), "10");
        assert_eq!(b.back().unwrap(), &(AI_PANEL_CAP + 9).to_string());
    }

    #[test]
    fn test_push_ai_line_wraps_on_enqueue() {
        let mut b = std::collections::VecDeque::new();
        push_ai_line(&mut b, "x".repeat(AI_PANEL_COLS * 2 + 5));
        assert_eq!(b.len(), 3, "入队即折成 3 条显示行");
        assert_eq!(ai_panel_row_count(&b), 3);
        assert!(b.iter().all(|r| r.chars().count() <= AI_PANEL_COLS));
    }

    #[test]
    fn test_ai_panel_rewrap_on_width_change() {
        let mut b = std::collections::VecDeque::new();
        push_ai_line(&mut b, "a".repeat(60));
        assert_eq!(ai_panel_row_count(&b), 2, "48 + 12 两行");
        rewrap_ai_rows(&mut b, 16);
        assert_eq!(ai_panel_row_count(&b), 4, "60 字符按 16 列重折为 4 行");
        assert!(b.iter().all(|r| r.chars().count() <= 16));
        assert_eq!(b.front().unwrap().len(), 16);
        // 宽度变化不影响已淘汰计数之外的正常推进
        assert_eq!(ai_dropped_rows(&b), 0);
    }

    #[test]
    fn test_wrap_for_panel_respects_display_width() {
        assert_eq!(wrap_for_panel("abcdef", 3), vec!["abc", "def"]);
        // CJK 按 2 列：宽 4 → 每行 2 个汉字
        assert_eq!(wrap_for_panel("中文中文", 4), vec!["中文", "中文"]);
        assert_eq!(wrap_for_panel("", 10), vec![""]);
        // 折行不丢字符
        let joined: String = wrap_for_panel("造 power_plant@(30,40)；推兵→(55,60)", AI_PANEL_COLS)
            .join("");
        assert!(joined.contains("power_plant") && joined.contains("推兵"));
    }

    #[test]
    fn test_ai_view_end_follows_latest_and_scrolls_history() {
        // 100 行历史、一屏 10 行：跟随最新 → 往上翻 3 行 → 再往上翻
        assert_eq!(ai_view_end(None, 1.0, 100, 10), Some(97));
        assert_eq!(ai_view_end(Some(97), 1.0, 100, 10), Some(94));
        // 顶到最旧：停在 visible（屏幕刚好填满历史前 10 行）
        assert_eq!(ai_view_end(Some(10), 1.0, 100, 10), Some(10));
        // 往下翻回最底 → 恢复跟随最新
        assert_eq!(ai_view_end(Some(98), -1.0, 100, 10), None);
        assert_eq!(ai_view_end(Some(90), -1.0, 100, 10), Some(93));
        // 历史不足一屏：只能跟随最新
        assert_eq!(ai_view_end(None, 1.0, 5, 10), None);
        assert_eq!(ai_view_end(Some(4), 1.0, 5, 10), None);
        // 没有滚动事件：保持锚点（新消息进来时视图不漂移）
        assert_eq!(ai_view_end(Some(50), 0.0, 100, 10), Some(50));
    }

    #[test]
    fn test_ai_view_page_paging() {
        // 100 行、一屏 10：跟随最新时翻上一页 → 90（显示 80..90）
        assert_eq!(ai_view_page(None, 1, 100, 10), Some(90));
        assert_eq!(ai_view_page(Some(90), 1, 100, 10), Some(80));
        // 顶到最旧：停在 visible
        assert_eq!(ai_view_page(Some(10), 1, 100, 10), Some(10));
        // 往下翻回最底 → 跟随最新
        assert_eq!(ai_view_page(Some(95), -1, 100, 10), None);
        assert_eq!(ai_view_page(Some(50), -1, 100, 10), Some(60));
        // 历史不足一屏
        assert_eq!(ai_view_page(None, 1, 5, 10), None);
    }

    #[test]
    fn test_end_sound_follows_watched_seat_when_spectating() {
        use std::collections::BTreeMap;
        let mut detail = BTreeMap::new();
        detail.insert(
            0u8,
            engine::PlayerResult { verdict: engine::Verdict::Win, reason: engine::Reason::Disconnect },
        );
        detail.insert(
            1u8,
            engine::PlayerResult { verdict: engine::Verdict::Lose, reason: engine::Reason::Disconnect },
        );
        let end = engine::EndState { outcome: engine::Outcome::Winner(0), detail };

        // 观战、正在看 AI（席位 1）→ 要播 DEFEAT，不是 victory
        assert_eq!(
            end_sound(&end, 8, true, Some(1)),
            Some(engine::Verdict::Lose)
        );
        // 观战、正在看胜方（席位 0）→ victory
        assert_eq!(end_sound(&end, 8, true, Some(0)), Some(engine::Verdict::Win));
        // 观战但没指定看谁 → 不播
        assert_eq!(end_sound(&end, 8, true, None), None);
        // 参赛 → 按自己的席位
        assert_eq!(end_sound(&end, 1, false, None), Some(engine::Verdict::Lose));
    }

    #[test]
    fn test_ai_panel_geometry_is_two_fifths_of_screen() {
        let (x, y, w, h) = ai_panel_rect(720.0);
        assert_eq!((x, y, w), (8.0, 8.0, AI_PANEL_W));
        assert!((h - 288.0).abs() < 0.01, "720 高时占 2/5 = 288px，实际 {h}");
        assert!(y + h <= 720.0 - 50.0 + 0.01, "不能压到消息条");
        assert!(ai_panel_visible_rows(720.0, 0) >= 12, "半屏高度仍应能看到十几行");
        assert!(ai_panel_visible_rows(720.0, 3) < ai_panel_visible_rows(720.0, 0));
    }

    #[test]
    fn test_ai_panel_state_reports_dead() {
        let mut b = std::collections::VecDeque::new();
        push_ai_line(&mut b, "T=1 造电厂".into());
        assert!(matches!(
            ai_panel_state(&b, Some("AI 掉线"), true),
            AiPanelState::Dead { .. }
        ));
        assert!(matches!(ai_panel_state(&b, None, false), AiPanelState::Hidden));
        assert!(matches!(ai_panel_state(&b, None, true), AiPanelState::Live(_)));
    }
    use protocol::{ConstructionView, EconomySummary, EntityView};

    fn def(
        footprint: (u32, u32),
        category: ItemCategory,
        is_conyard: bool,
        produces: Option<ItemCategory>,
        cost: i64,
    ) -> ItemDef {
        ItemDef {
            footprint,
            hp: 1000,
            cost,
            power: 0,
            can_deploy: false,
            produces_conyard: false,
            is_conyard,
            category,
            produces,
            build_time: 100,
            speed: 0,
            weapon: None,
            armor_permille: 1000,
            is_refinery: false,
            mine_ore: None,
            requires: None,
        }
    }

    const CONYARD: u32 = 1;
    const BARRACKS: u32 = 2;
    const POWER: u32 = 3;
    const INFANTRY: u32 = 4;
    const BUNKER: u32 = 5;
    const ANTI_TANK: u32 = 6;

    fn defense_def(cost: i64, damage: i64, range: i64, cooldown_ticks: u64) -> ItemDef {
        let mut d = def((1, 1), ItemCategory::Defense, false, None, cost);
        d.weapon = Some(engine::ruleset::WeaponDef { damage, range, cooldown_ticks });
        d.requires = Some(BARRACKS);
        d
    }

    fn rules() -> Ruleset {
        let mut items = std::collections::BTreeMap::new();
        items.insert(CONYARD, def((3, 2), ItemCategory::Building, true, None, 2000));
        items.insert(
            BARRACKS,
            def((2, 2), ItemCategory::Building, false, Some(ItemCategory::Infantry), 500),
        );
        items.insert(POWER, def((2, 2), ItemCategory::Building, false, None, 600));
        items.insert(INFANTRY, def((1, 1), ItemCategory::Infantry, false, None, 200));
        items.insert(BUNKER, defense_def(500, 14, 5, 10));
        items.insert(ANTI_TANK, defense_def(900, 60, 6, 40));
        Ruleset { items, ..Ruleset::default() }
    }

    fn unit(kind: u32) -> EntityView {
        EntityView {
            id: 2,
            owner: 0,
            kind,
            pos_x: 0,
            pos_y: 0,
            hp: 800,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        }
    }

    fn conyard(constructing: Option<ConstructionView>) -> EntityView {
        EntityView {
            id: 1,
            owner: 0,
            kind: CONYARD,
            pos_x: 0,
            pos_y: 0,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        }
    }

    fn obs(entities: Vec<EntityView>) -> Observation {
        Observation {
            tick: 0,
            you: 0,
            entities,
            economy: EconomySummary { funds: 10_000, power_supply: 0, power_demand: 0 },
            production: vec![],
            pending_placement: vec![],
            ore: vec![],
            ore_tick: 0,
            spectator_economy: None,
            end_state: None,
            delta: None,
            allies: vec![],
            alive_players: vec![],
            eliminated: vec![],
        }
    }

    #[test]
    fn test_own_elimination_detection() {
        let r = PlayerResultView {
            verdict: protocol::VerdictView::Lose,
            reason: protocol::ReasonView::Rout,
        };
        let mut o = obs(vec![]);
        assert!(own_elimination(&o, 0).is_none(), "旧宿主/空 alive 不误判");

        o.alive_players = vec![0, 1];
        o.eliminated = vec![];
        assert!(own_elimination(&o, 0).is_none(), "存活中");

        o.alive_players = vec![1];
        o.eliminated = vec![(0, r)];
        assert_eq!(own_elimination(&o, 0), Some(r), "自己已出局");
        assert!(own_elimination(&o, 1).is_none(), "别人出局不影响我");
    }

    /// 电力三档（绿/黄/红）：缺电红 + 比例、紧张黄、充足绿；无负载灰。
    #[test]
    fn test_power_status_thresholds() {
        // 无负载：灰、满条。
        assert_eq!(power_status(100, 0, true), (1.0, 0x5a6470, "无负载"));
        // 缺电：红、条形 = 供需比（60/120 = 0.5）。
        let (frac, col, label) = power_status(60, 120, true);
        assert_eq!(col, 0xd84a4a);
        assert_eq!(label, "缺电");
        assert!((frac - 0.5).abs() < 1e-6, "缺电条形 = supply/demand");
        // 够用但 < 125%：黄（100/100、100/90）。
        assert_eq!(power_status(100, 100, true), (1.0, 0xd8b23a, "电力紧张"));
        assert_eq!(power_status(100, 90, true), (1.0, 0xd8b23a, "电力紧张"));
        // ≥ 125%：绿（100/80 恰好 125% 算充足；200/100 富余）。
        assert_eq!(power_status(100, 80, true), (1.0, 0x78c878, "电力充足"));
        assert_eq!(power_status(200, 100, true), (1.0, 0x78c878, "电力充足"));
        // 英文文案。
        assert_eq!(power_status(60, 120, false), (0.5, 0xd84a4a, "LOW POWER"));
    }

    /// 回归：MCV 刚部署（建造厂**在建** 100 tick ≈ 5s）时，建造图标必须置灰并
    /// 给出「建造厂施工中」——否则点击看起来可用、引擎静默拒，手感像点击失灵。
    #[test]
    fn test_can_enqueue_blocks_while_conyard_under_construction() {
        let r = rules();
        let building = obs(vec![conyard(Some(ConstructionView { progress: 3, total: 100 }))]);
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&building), &r, 0, BARRACKS),
            (false, "建造厂施工中"),
            "施工中的建造厂不能作为生产前置"
        );
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&building), &r, 0, POWER),
            (false, "建造厂施工中")
        );

        let ready = obs(vec![conyard(None)]);
        assert_eq!(can_enqueue(Lang::Zh, Some(&ready), &r, 0, BARRACKS), (true, ""));
        assert_eq!(can_enqueue(Lang::Zh, Some(&ready), &r, 0, POWER), (true, ""));

        // 无建造厂 → 仍是「缺少生产建筑」（与施工中区分开）
        let none = obs(vec![]);
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&none), &r, 0, BARRACKS),
            (false, "缺少生产建筑")
        );
    }

    /// 欠款入队：资金 0 时只要有生产建筑仍可点；同类别排队满 100 条才置灰「队列已满」。
    #[test]
    fn test_can_enqueue_ignores_funds_and_caps_unit_queue_at_100() {
        let r = rules();
        let mut o = obs(vec![conyard(None), unit(BARRACKS)]);
        o.economy.funds = 0;
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, BARRACKS), (true, ""), "0 元也能造建筑");
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, INFANTRY), (true, ""), "0 元也能训步兵");
        o.production = (0..100)
            .map(|_| protocol::QueueItemView {
                item: INFANTRY,
                category: ProductionCategory::Infantry,
                progress: 0,
                total: 1,
            })
            .collect();
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&o), &r, 0, INFANTRY),
            (false, "队列已满"),
            "同类别 100 条封顶"
        );
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, BARRACKS), (true, ""), "建筑不受单位队列上限影响");
    }


    // ---- P4 C1：HUD 命中唯一判定 ----

    #[test]
    fn test_hud_hit_covers_sidebar() {
        let screen = (1280.0, 720.0);
        let l = HudLayout::default();
        assert!(hud_hit(screen, (1280.0 - 100.0, 600.0), &l));
        assert!(hud_hit(screen, (1280.0 - 10.0, 700.0), &l));
    }

    #[test]
    fn test_hud_hit_covers_selection_panel() {
        let screen = (1280.0, 720.0);
        let l = HudLayout::default();
        assert!(hud_hit(screen, (100.0, 650.0), &l));
    }

    #[test]
    fn test_hud_hit_world_center_false() {
        let screen = (1280.0, 720.0);
        let l = HudLayout::default();
        assert!(!hud_hit(screen, (640.0, 360.0), &l));
    }

    #[test]
    fn test_hud_hit_ai_panel_only_in_llm_mode() {
        let screen = (1280.0, 720.0);
        let pt = (20.0, 20.0);
        let none = HudLayout { ai_panel: None, ..Default::default() };
        let some = HudLayout { ai_panel: Some(ai_panel_rect(720.0)), ..Default::default() };
        assert!(!hud_hit(screen, pt, &none));
        assert!(hud_hit(screen, pt, &some));
    }

    // ---- P4 C6：AI 面板锚点全局行号 ----

    #[test]
    fn test_ai_panel_anchor_stable_after_eviction() {
        let mut b = std::collections::VecDeque::new();
        for i in 0..600 {
            push_ai_line(&mut b, format!("{i}"));
        }
        let visible = 10usize;
        let dropped = ai_dropped_rows(&b);
        assert_eq!(b.len(), AI_PANEL_CAP);
        assert_eq!(dropped, 88, "600 行只留 512 行 → 淘汰 88 行");
        // 视图钉在全局第 300 行（首行 = 300）：底部全局行号 = 300 + visible。
        let end_global = Some(300 + visible);
        for i in 600..610 {
            push_ai_line(&mut b, format!("{i}"));
        }
        let dropped2 = ai_dropped_rows(&b);
        assert_eq!(dropped2, 98);
        let local_rows2 = ai_panel_row_count(&b);
        let local_end = ai_local_view(end_global, dropped2, local_rows2, visible).expect("仍钉在历史");
        let rows: Vec<String> = b
            .iter()
            .flat_map(|l| wrap_for_panel(l, AI_PANEL_COLS))
            .collect();
        let start = local_end - visible;
        assert_eq!(rows[start], "300", "新消息到来后视图首行仍是不漂移的全局第 300 行");
    }

    #[test]
    fn test_ai_panel_anchor_clamps_when_evicted() {
        let mut b = std::collections::VecDeque::new();
        for i in 0..600 {
            push_ai_line(&mut b, format!("{i}"));
        }
        let visible = 10usize;
        let dropped = ai_dropped_rows(&b);
        let local_rows = ai_panel_row_count(&b);
        // 钉在已被淘汰的全局第 50 行（底部全局行号 = 60）。
        let local_end = ai_local_view(Some(60), dropped, local_rows, visible).expect("钳到最旧");
        let rows: Vec<&String> = b.iter().collect();
        let start = local_end - visible;
        assert_eq!(rows[start], "88", "被淘汰锚点钳到当前最旧一行");
    }

    #[test]
    fn test_ai_panel_follow_mode_unchanged() {
        let mut b = std::collections::VecDeque::new();
        for i in 0..20 {
            push_ai_line(&mut b, format!("{i}"));
        }
        let visible = 10usize;
        let dropped = ai_dropped_rows(&b);
        let local_rows = ai_panel_row_count(&b);
        assert_eq!(ai_local_view(None, dropped, local_rows, visible), None);
        let rows: Vec<&String> = b.iter().collect();
        assert_eq!(rows[local_rows - visible], "10", "跟随最新显示最后一屏");
        push_ai_line(&mut b, "20".to_string());
        assert_eq!(ai_local_view(None, ai_dropped_rows(&b), ai_panel_row_count(&b), visible), None);
        assert_eq!(ai_global_view(None, 5), None);
    }

    // ---- P4 C7 / P1 E5：入队判定与引擎同口径 ----

    #[test]
    fn test_can_enqueue_matches_engine_queue_cap() {
        let r = rules();
        let cap = engine::MAX_QUEUE_PER_CATEGORY;
        assert_eq!(cap, r.max_queue_per_category);
        let mut o = obs(vec![conyard(None), unit(BARRACKS)]);
        let mk = |n: usize| -> Vec<protocol::QueueItemView> {
            (0..n)
                .map(|_| protocol::QueueItemView {
                    item: INFANTRY,
                    category: ProductionCategory::Infantry,
                    progress: 0,
                    total: 1,
                })
                .collect()
        };
        o.production = mk(cap - 1);
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, INFANTRY), (true, ""), "cap-1 仍可点");
        o.production = mk(cap);
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&o), &r, 0, INFANTRY),
            (false, "队列已满"),
            "达到规则表上限时置灰"
        );
        // 读取规则表字段而非写死 100。
        let mut r2 = rules();
        r2.max_queue_per_category = 2;
        o.production = mk(2);
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&o), &r2, 0, INFANTRY),
            (false, "队列已满")
        );
        o.production = mk(1);
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r2, 0, INFANTRY), (true, ""));
    }

    #[test]
    fn test_can_enqueue_building_disabled_while_pending() {
        let r = rules();
        let mut o = obs(vec![conyard(None)]);
        // 待放置的兵营占住建筑槽 → 其他建筑（哪怕不同 kind）也置灰。
        o.pending_placement = vec![BARRACKS];
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&o), &r, 0, POWER),
            (false, "已在建造"),
            "任意 pending 建筑都占用建筑单槽（P1 E5）"
        );
        o.pending_placement = vec![];
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, POWER), (true, ""));
    }

    // ---- 防御建筑 4 页签 ----

    #[test]
    fn test_sidebar_has_four_tabs_and_defense_category() {
        let r = rules();
        let tabs = tab_rects_for((1280.0, 720.0));
        assert_eq!(tabs.len(), 4, "建造/防御/步兵/载具 4 页签");
        // 不重叠且都在右侧栏内。
        for i in 0..tabs.len() {
            assert!(tabs[i].0 >= 1280.0 - SIDEBAR_W - 0.01 && tabs[i].0 + tabs[i].2 <= 1280.0, "页签在侧栏内");
            for j in (i + 1)..tabs.len() {
                assert!(tabs[i].0 + tabs[i].2 <= tabs[j].0 + 0.01, "页签 {i}/{j} 不重叠");
            }
        }
        assert_eq!(sidebar_tab(&r.items[&CONYARD]), 0, "建造厂归建造");
        assert_eq!(sidebar_tab(&r.items[&BUNKER]), 1, "机枪碉堡归防御");
        assert_eq!(sidebar_tab(&r.items[&ANTI_TANK]), 1, "反坦克炮塔归防御");
        assert_eq!(sidebar_tab(&r.items[&INFANTRY]), 2, "步兵归步兵页");
        let tab1: Vec<u32> = icon_rects_for((1280.0, 720.0), &r, 1).into_iter().map(|(k, _)| k).collect();
        assert_eq!(tab1, vec![BUNKER, ANTI_TANK], "防御页只列防御建筑");
        let tab0: Vec<u32> = icon_rects_for((1280.0, 720.0), &r, 0).into_iter().map(|(k, _)| k).collect();
        assert!(!tab0.contains(&BUNKER) && !tab0.contains(&ANTI_TANK), "防御建筑不混入建造页");
        // 只有建造厂、没有兵营：防御建筑置灰（需要前置兵营）。
        let only_cy = obs(vec![conyard(None)]);
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&only_cy), &r, 0, BUNKER),
            (false, "缺少前置建筑（需要兵营）"),
            "无兵营不得造碉堡"
        );
        // 兵营完成后可下单；建筑槽忙时置灰（沿用既有规则）。
        let o = obs(vec![conyard(None), unit(BARRACKS)]);
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, BUNKER), (true, ""));
        assert_eq!(can_enqueue(Lang::Zh, Some(&o), &r, 0, ANTI_TANK), (true, ""));
        // 兵营在建（constructing）不算完成。
        let mut building_barracks = unit(BARRACKS);
        building_barracks.constructing = Some(protocol::ConstructionView { progress: 1, total: 2 });
        let o2 = obs(vec![conyard(None), building_barracks]);
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&o2), &r, 0, BUNKER),
            (false, "缺少前置建筑（需要兵营）"),
            "兵营在建不得造碉堡"
        );
        // 四栏独立：核心建筑队列/待放置在忙时，防御建筑仍可下单。
        let mut core_busy = o.clone();
        core_busy.production = vec![protocol::QueueItemView {
            item: POWER,
            category: ProductionCategory::Building,
            progress: 0,
            total: 600_000,
        }];
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&core_busy), &r, 0, BUNKER),
            (true, ""),
            "核心建筑在造不阻塞防御建筑"
        );
        let mut pending = o.clone();
        pending.pending_placement = vec![BUNKER];
        assert_eq!(can_enqueue(Lang::Zh, Some(&pending), &r, 0, ANTI_TANK), (false, "已在建造"));
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&pending), &r, 0, POWER),
            (true, ""),
            "防御建筑待放置不阻塞核心建筑"
        );
        let mut pending_core = o.clone();
        pending_core.pending_placement = vec![POWER];
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&pending_core), &r, 0, BUNKER),
            (true, ""),
            "核心建筑待放置不阻塞防御建筑"
        );
        let mut def_busy = o.clone();
        def_busy.production = vec![protocol::QueueItemView {
            item: BUNKER,
            category: ProductionCategory::Defense,
            progress: 0,
            total: 500_000,
        }];
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&def_busy), &r, 0, BUNKER),
            (false, "已在建造"),
            "防御栏自身仍单槽"
        );
        assert_eq!(
            can_enqueue(Lang::Zh, Some(&def_busy), &r, 0, POWER),
            (true, ""),
            "防御建筑在造不阻塞核心建筑"
        );
    }
}

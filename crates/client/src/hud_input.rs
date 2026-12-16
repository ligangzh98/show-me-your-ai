//! HUD 点击判定（纯输入层，不依赖 macroquad）：侧栏 / 设置面板 / 页签 / 图标 /
//! 选中面板按钮 / 雷达 / 音频开关 → 指令或本地状态变化。
//!
//! 与 `ui.rs` 的绘制共用同一套 `*_for(screen)` 布局矩形，单测无需窗口上下文。

use engine::ruleset::Ruleset;
use protocol::{Observation, PlayerCommand, PlayerId};

use crate::input::UiState;
use crate::l10n;
use crate::ui::{self, HudLayout};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudButton {
    Left,
    Right,
}

/// 一次鼠标按下事件（屏幕像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputEvent {
    pub x: f32,
    pub y: f32,
    pub button: HudButton,
}

impl InputEvent {
    /// 从抽象输入事件提取按下（`Ev::Down`）。
    pub fn from_ev(ev: crate::input::Ev) -> Option<Self> {
        match ev {
            crate::input::Ev::Down { x, y, right } => Some(InputEvent {
                x,
                y,
                button: if right { HudButton::Right } else { HudButton::Left },
            }),
            _ => None,
        }
    }
}

/// HUD 点击结果：发给引擎的指令、是否吞掉本次点击、是否确认退出、是否播点击音。
#[derive(Debug, Default)]
pub struct HudResult {
    pub cmds: Vec<PlayerCommand>,
    pub consumed: bool,
    pub quit: bool,
    pub click_sfx: bool,
}

/// 空观察面（尚未收到首帧时 HUD 按钮仍可用）。
pub fn empty_obs(slot: PlayerId) -> Observation {
    Observation {
        tick: 0,
        you: slot,
        entities: Vec::new(),
        economy: protocol::EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
        production: Vec::new(),
        pending_placement: Vec::new(),
        ore: Vec::new(),
        ore_tick: 0,
        spectator_economy: None,
        end_state: None,
        delta: None,
        allies: Vec::new(),
        alive_players: Vec::new(),
        eliminated: Vec::new(),
    }
}

/// 处理一次 HUD 点击。`consumed = true` 时调用方不得再把该按下交给世界输入。
pub fn hud_click(
    ui: &mut UiState,
    obs: &Observation,
    rules: &Ruleset,
    layout: &HudLayout,
    ev: &InputEvent,
) -> HudResult {
    let screen = layout.screen;
    let (x, y) = (ev.x, ev.y);
    let inside = |r: (f32, f32, f32, f32)| {
        x >= r.0 && x <= r.0 + r.2 && y >= r.1 && y <= r.1 + r.3
    };
    let mut res = HudResult::default();
    match ev.button {
        HudButton::Left => {
            // 选中面板：建筑「维修 / 出售」（面板在游戏区，先于世界点击消费）。
            if let Some(&id) = ui.selection.first() {
                if let Some(e) = obs.entities.iter().find(|e| e.id == id) {
                    let is_building = rules
                        .items
                        .get(&e.kind)
                        .map(|d| d.is_structure())
                        .unwrap_or(false);
                    if is_building && e.owner == ui.slot {
                        let (rr, sr) = ui::selection_action_rects_for(screen);
                        if inside(rr) {
                            res.cmds.extend(ui.set_repair(id, !e.repairing));
                            res.consumed = true;
                            return res;
                        } else if inside(sr) {
                            res.cmds.extend(ui.sell(id));
                            res.consumed = true;
                            return res;
                        }
                    }
                }
            }
            // 设置面板（模态）：打开时优先吃掉点击。
            if ui.settings_open {
                let mut handled = false;
                for (i, r) in ui::settings_tab_rects_for(screen) {
                    if inside(r) {
                        ui.settings_page = i;
                        ui.quit_armed = false;
                        handled = true;
                        break;
                    }
                }
                if !handled && ui.settings_page == 0 {
                    if inside(ui::quit_button_rect_for(screen)) {
                        handled = true;
                        if ui.quit_armed {
                            res.quit = true;
                            res.consumed = true;
                            return res;
                        }
                        ui.quit_armed = true;
                        ui.status = l10n::t("status_quit_confirm").into();
                    }
                    if !handled {
                        for (permille, r) in ui::speed_button_rects_for(screen) {
                            if inside(r) {
                                handled = true;
                                res.cmds.extend(ui.set_speed(permille));
                                break;
                            }
                        }
                    }
                    if !handled {
                        for (zoom, r) in ui::zoom_button_rects_for(screen) {
                            if inside(r) {
                                handled = true;
                                ui.camera.zoom = zoom;
                                ui.camera.clamp_to_map(layout.map_w, layout.map_h, screen);
                                res.click_sfx = true;
                                break;
                            }
                        }
                    }
                } else if !handled {
                    for (i, r) in ui::audio_toggle_rects_for(screen) {
                        if inside(r) {
                            handled = true;
                            match i {
                                0 => ui.audio_master = !ui.audio_master,
                                1 => ui.audio_build = !ui.audio_build,
                                _ => ui.audio_eva = !ui.audio_eva,
                            }
                            let on = match i {
                                0 => ui.audio_master,
                                1 => ui.audio_build,
                                _ => ui.audio_eva,
                            };
                            let name = match i {
                                0 => l10n::t("master_sfx"),
                                1 => l10n::t("build_sfx"),
                                _ => l10n::t("eva_voice"),
                            };
                            let state = if on { l10n::t("on") } else { l10n::t("off") };
                            ui.status = l10n::fmt("status_toggle", &[name, state]);
                            res.click_sfx = true;
                            break;
                        }
                    }
                }
                if handled {
                    ui.quit_armed = ui.quit_armed && ui.settings_page == 0;
                    res.consumed = true;
                    return res;
                }
                // 未命中面板控件：点设置按钮或面板外任何地方都关闭面板（不穿透）。
                ui.settings_open = false;
                ui.quit_armed = false;
                res.consumed = true;
                return res;
            }
            // 侧栏底部「设置」按钮。
            if inside(ui::settings_button_rect_for(screen)) {
                ui.settings_open = !ui.settings_open;
                res.consumed = true;
                return res;
            }
            // 页签。
            for (i, r) in ui::tab_rects_for(screen).iter().enumerate() {
                if inside(*r) {
                    ui.active_tab = i;
                    res.consumed = true;
                    return res;
                }
            }
            // 雷达点击 = 相机跳转（旁观也允许）。
            let r = ui::radar_rect_for(screen);
            if inside(r) {
                let gx = ((x - r.0) / r.2 * layout.map_w as f32)
                    .clamp(0.0, layout.map_w as f32);
                let gy = ((y - r.1) / r.3 * layout.map_h as f32)
                    .clamp(0.0, layout.map_h as f32);
                ui.camera.x = gx;
                ui.camera.y = gy;
                ui.camera.clamp_to_map(layout.map_w, layout.map_h, screen);
                res.consumed = true;
                return res;
            }
            // 图标格 = 点选条目（与 B 菜单同一路径）；不可建造 → 只提示，不发指令。
            // PF10：icon_rects 由调用方每帧算一次放进 HudLayout（缺失时兜底重算一次）。
            let computed;
            let icons: &[(u32, (f32, f32, f32, f32))] = if layout.icon_rects.is_empty() {
                computed = ui::icon_rects_for(screen, rules, ui.active_tab);
                &computed
            } else {
                &layout.icon_rects
            };
            let icon_hit = icons.iter().find(|(_, r)| inside(*r)).copied();
            if let Some((item, _)) = icon_hit {
                let (ok, why) =
                    ui::can_enqueue(ui.lang, Some(obs), rules, ui.slot, item);
                let ready = obs.pending_placement.contains(&item);
                if ok || ready || icons.is_empty() {
                    let cmds = ui.pick_item_obs(obs, rules, item);
                    res.cmds.extend(cmds);
                } else {
                    ui.status = l10n::fmt_lang(ui.lang, "status_not_buildable", &[why]);
                }
                res.consumed = true;
                return res;
            }
        }
        HudButton::Right => {
            // 右键侧栏图标 = 取消该类别最后一条生产（退款按剩余进度）。
            let computed;
            let icons: &[(u32, (f32, f32, f32, f32))] = if layout.icon_rects.is_empty() {
                computed = ui::icon_rects_for(screen, rules, ui.active_tab);
                &computed
            } else {
                &layout.icon_rects
            };
            let hit = icons.iter().find(|(_, r)| inside(*r)).copied();
            if let Some((item, _)) = hit {
                let cmds = ui.cancel_item_rules(rules, item);
                res.cmds.extend(cmds);
                res.consumed = true;
                return res;
            }
        }
    }
    // 侧栏/选中面板/AI 面板/设置面板空白处：吞掉点击，不穿透到世界（C1）。
    if ui::hud_hit(screen, (x, y), layout) {
        res.consumed = true;
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ruleset::ItemCategory;
    use crate::input::{Camera, UiState};
    use engine::ruleset::ItemDef;
    use protocol::EntityView;
    use std::collections::BTreeMap;

    fn def(cat: ItemCategory, is_conyard: bool, produces: Option<ItemCategory>) -> ItemDef {
        ItemDef {
            footprint: (2, 2),
            hp: 1000,
            cost: 600,
            power: 0,
            can_deploy: false,
            produces_conyard: false,
            is_conyard,
            category: cat,
            produces,
            build_time: 10,
            speed: if cat == ItemCategory::Building { 0 } else { 5 },
            weapon: None,
            armor_permille: 1000,
            is_refinery: false,
            mine_ore: None,
            requires: None,
        }
    }

    fn rules() -> Ruleset {
        let mut items = BTreeMap::new();
        items.insert(1u32, def(ItemCategory::Building, true, None)); // 建造厂
        items.insert(2u32, def(ItemCategory::Building, false, None)); // 发电厂（可 Build）
        items.insert(3u32, def(ItemCategory::Infantry, false, None));
        Ruleset { items, ..Ruleset::default() }
    }

    fn obs_with_conyard() -> Observation {
        let mut o = empty_obs(0);
        o.entities.push(EntityView {
            id: 1,
            owner: 0,
            kind: 1,
            pos_x: 0,
            pos_y: 0,
            hp: 1000,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,        });
        o
    }

    fn ui() -> UiState {
        UiState::new(0, false, Camera { x: 2.0, y: 2.0, zoom: 48.0 })
    }

    fn layout() -> HudLayout {
        HudLayout { screen: (1280.0, 720.0), ..Default::default() }
    }

    #[test]
    fn test_click_settings_button_consumes() {
        let r = rules();
        let o = obs_with_conyard();
        let l = layout();
        let mut u = ui();
        let b = ui::settings_button_rect_for(l.screen);
        let ev = InputEvent { x: b.0 + b.2 / 2.0, y: b.1 + b.3 / 2.0, button: HudButton::Left };
        let res = hud_click(&mut u, &o, &r, &l, &ev);
        assert!(res.consumed);
        assert!(res.cmds.is_empty());
        assert!(u.settings_open, "点设置按钮打开设置面板");
    }

    #[test]
    fn test_click_build_icon_emits_build() {
        let r = rules();
        let o = obs_with_conyard();
        let l = layout();
        let mut u = ui();
        let (_, rect) = ui::icon_rects_for(l.screen, &r, u.active_tab)
            .into_iter()
            .find(|(kind, _)| *kind == 2)
            .expect("建筑页有发电厂图标");
        let ev = InputEvent { x: rect.0 + rect.2 / 2.0, y: rect.1 + rect.3 / 2.0, button: HudButton::Left };
        let res = hud_click(&mut u, &o, &r, &l, &ev);
        assert!(res.consumed);
        assert_eq!(res.cmds.len(), 1);
        assert!(
            matches!(&res.cmds[0].kind, protocol::CommandKind::Build { item } if *item == 2),
            "应产生 Build{{item:2}}，实际 {:?}",
            res.cmds[0].kind
        );
    }

    #[test]
    fn test_click_sidebar_blank_consumes_without_command() {
        let r = rules();
        let o = obs_with_conyard();
        let l = layout();
        let mut u = ui();
        u.selection = vec![1];
        let ev = InputEvent { x: l.screen.0 - 5.0, y: 300.0, button: HudButton::Left };
        let res = hud_click(&mut u, &o, &r, &l, &ev);
        assert!(res.consumed, "侧栏空白处吞掉点击（C1）");
        assert!(res.cmds.is_empty(), "不得产生 Move 等世界指令");
    }
}

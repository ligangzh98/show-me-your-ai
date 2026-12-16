//! 新观察帧到达时的一次性差分缓存（纯函数 + 轻量状态；不依赖 macroquad）。
//!
//! 负责把「逐帧轮询观察面」收敛为「每个新 tick 只差分一次」：矿量快照、
//! 朝向/炮塔缓存、实体出现/消失、掉血、敌军来袭与基地遭袭播报依据。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use engine::ruleset::Ruleset;
use engine::MapData;
use protocol::{EntityId, EntityView, Observation, PlayerId, COORD_SCALE};

use crate::input::{Facings, Turrets};

/// 「敌军来袭」判定半径（格）：敌方作战单位进入己方任意实体这么近才播报。
pub const THREAT_RADIUS: f32 = 8.0;
/// 威胁判定空间分桶边长（格）：与 PF2 引擎侧同思路，客户端用 HashMap 即可。
const THREAT_BUCKET: f32 = 8.0;

/// 进入己方任意实体 `THREAT_RADIUS` 格内的敌方武装单位 id（分桶后只查邻近桶）。
pub fn threat_ids(
    entities: &[EntityView],
    my_slot: PlayerId,
    rules: &Ruleset,
) -> BTreeSet<EntityId> {
    let scale = COORD_SCALE as f32;
    let mut buckets: HashMap<(i32, i32), Vec<(f32, f32)>> = HashMap::new();
    let mut mine_count = 0usize;
    for e in entities.iter().filter(|e| e.owner == my_slot) {
        let (mx, my) = (e.pos_x as f32 / scale, e.pos_y as f32 / scale);
        let key = ((mx / THREAT_BUCKET).floor() as i32, (my / THREAT_BUCKET).floor() as i32);
        buckets.entry(key).or_default().push((mx, my));
        mine_count += 1;
    }
    let mut threats = BTreeSet::new();
    if mine_count == 0 {
        return threats;
    }
    for e in entities.iter().filter(|e| e.owner != my_slot) {
        let armed = rules
            .items
            .get(&e.kind)
            .map(|d| d.weapon.is_some())
            .unwrap_or(false);
        if !armed {
            continue;
        }
        let (ex, ey) = (e.pos_x as f32 / scale, e.pos_y as f32 / scale);
        let (bx0, bx1) = (
            ((ex - THREAT_RADIUS) / THREAT_BUCKET).floor() as i32,
            ((ex + THREAT_RADIUS) / THREAT_BUCKET).floor() as i32,
        );
        let (by0, by1) = (
            ((ey - THREAT_RADIUS) / THREAT_BUCKET).floor() as i32,
            ((ey + THREAT_RADIUS) / THREAT_BUCKET).floor() as i32,
        );
        let mut hit = false;
        'buckets: for by in by0..=by1 {
            for bx in bx0..=bx1 {
                if let Some(pts) = buckets.get(&(bx, by)) {
                    for &(mx, my) in pts {
                        if (ex - mx).hypot(ey - my) <= THREAT_RADIUS {
                            hit = true;
                            break 'buckets;
                        }
                    }
                }
            }
        }
        if hit {
            threats.insert(e.id);
        }
    }
    threats
}


/// 一个新观察 tick 的一次性差分事件（供 EVA 播报 / 音效消费）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FrameEvents {
    /// 本 tick 新出现的己方实体 `(id, kind)`（按观察序）。
    pub new_own: Vec<(EntityId, u32)>,
    /// 当前进入威胁圈的敌方武装单位 id。
    pub threats: BTreeSet<EntityId>,
    /// 相对上一 tick 是否有**新**敌人进入威胁圈。
    pub fresh_threat: bool,
    /// 本 tick 是否有己方建筑掉血（基地遭袭）。
    pub base_attacked: bool,
    /// 本 tick 是否有任意实体掉血（枪声）。
    pub any_damaged: bool,
    /// 相对上一 tick 消失的实体 `(id, owner, is_conyard)`（爆炸/敌建造厂被毁）。
    pub disappeared: Vec<(EntityId, PlayerId, bool)>,
}

impl FrameEvents {
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.new_own.is_empty()
            && self.threats.is_empty()
            && !self.fresh_threat
            && !self.base_attacked
            && !self.any_damaged
            && self.disappeared.is_empty()
    }
}

/// 开火特效寿命（观察 tick 数；20Hz 下 3 tick ≈ 150ms）。
pub const SHOT_FX_TICKS: u64 = 3;

/// 一次开火事件（观察期差分派生；渲染用，不进权威状态）。
#[derive(Debug, Clone, PartialEq)]
pub struct ShotFx {
    pub from_id: EntityId,
    pub owner: PlayerId,
    /// 射手中心 → 目标中心（世界格坐标；目标已消失时沿炮塔朝向延伸）。
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub heavy: bool,
    /// 触发该特效的观察 tick（用于淡出）。
    pub tick: u64,
}

fn entity_center(rules: &Ruleset, e: &EntityView) -> (f32, f32) {
    let (fw, fh) = rules
        .items
        .get(&e.kind)
        .map(|d| (d.footprint.0 as f32, d.footprint.1 as f32))
        .unwrap_or((1.0, 1.0));
    (
        e.pos_x as f32 / COORD_SCALE as f32 + fw * 0.5,
        e.pos_y as f32 / COORD_SCALE as f32 + fh * 0.5,
    )
}

fn dir_vec(d: u8) -> (f32, f32) {
    match d % 8 {
        0 => (1.0, 0.0),
        1 => (0.7071, 0.7071),
        2 => (0.0, 1.0),
        3 => (-0.7071, 0.7071),
        4 => (-1.0, 0.0),
        5 => (-0.7071, -0.7071),
        6 => (0.0, -1.0),
        _ => (0.7071, -0.7071),
    }
}

/// 是否在本次观察帧「刚开火」：攻击冷却被重置为武器冷却（相比上一帧上升）。
fn fired_this_tick(prev_cd: Option<u64>, e: &EntityView, cooldown_ticks: u64) -> bool {
    if cooldown_ticks == 0 {
        return false;
    }
    match prev_cd {
        Some(prev) => e.attack_cooldown > prev,
        None => e.attack_target.is_some() && e.attack_cooldown >= cooldown_ticks,
    }
}

/// 新观察帧差分缓存：矿量快照、朝向/炮塔、实体出现/消失/掉血、威胁圈。
pub struct ObsCache {
    /// 矿脉剩余储量（行主序；由观察面 `Observation::ore` 覆盖）。
    pub ore_now: Vec<u32>,
    map_w: u32,
    pub facings: Facings,
    pub turrets: Turrets,
    pub seen: BTreeSet<EntityId>,
    pub prev_hp: BTreeMap<EntityId, i64>,
    prev_meta: BTreeMap<EntityId, (PlayerId, bool)>,
    pub threat_ids: BTreeSet<EntityId>,
    /// 最近一次下发**全量**矿脉数据的观察 tick（PF5：空 `ore` 帧沿用缓存）。
    pub ore_tick: u64,
    last_tick: Option<u64>,
    /// 开火特效队列（按 `SHOT_FX_TICKS` 淡出清理）。
    pub shot_fx: Vec<ShotFx>,
    /// 上一观察帧攻击冷却（识别冷却重置 = 本 tick 开火）。
    prev_cd: BTreeMap<EntityId, u64>,
    /// 上一观察帧实体中心（目标被击毁同 tick 消失时仍可画曳光弹终点）。
    prev_pos: BTreeMap<EntityId, (f32, f32)>,
}

impl ObsCache {
    pub fn new(map: &MapData) -> Self {
        ObsCache {
            ore_now: map.ore.clone(),
            map_w: map.w,
            facings: Facings::default(),
            turrets: Turrets::default(),
            seen: BTreeSet::new(),
            prev_hp: BTreeMap::new(),
            prev_meta: BTreeMap::new(),
            threat_ids: BTreeSet::new(),
            ore_tick: 0,
            last_tick: None,
            shot_fx: Vec::new(),
            prev_cd: BTreeMap::new(),
            prev_pos: BTreeMap::new(),
        }
    }

    /// 新观察帧到达时调用；同一 `obs.tick` 重复调用返回空事件（只差分一次）。
    pub fn on_new_obs(
        &mut self,
        obs: &Observation,
        rules: &Ruleset,
        my_slot: PlayerId,
    ) -> FrameEvents {
        if self.last_tick == Some(obs.tick) {
            return FrameEvents::default();
        }
        self.last_tick = Some(obs.tick);

        // PF5：`ore` 每 20 tick 才发一次全量（`ore_tick == tick`），其余帧空列表
        // 且 `ore_tick` 指向最近一次全量 tick；空帧沿用上次缓存，不覆盖。
        // 兼容旧宿主（每帧都带非空 ore、ore_tick 缺省 0）：非空 ore 也视为全量。
        let ore_full = obs.ore_tick == obs.tick || !obs.ore.is_empty();
        if ore_full {
            // 矿脉储量以观察面为准（稀疏列表 → 行主序缓冲；采空格自然归零）。
            for v in self.ore_now.iter_mut() {
                *v = 0;
            }
            for cell in &obs.ore {
                let idx = cell.y as usize * self.map_w as usize + cell.x as usize;
                if let Some(slot) = self.ore_now.get_mut(idx) {
                    *slot = cell.amount.min(u32::MAX as u64) as u32;
                }
            }
            self.ore_tick = if obs.ore_tick == obs.tick { obs.ore_tick } else { obs.tick };
        }

        // PF10：新帧到达时清理已消失实体的缓存（facings / turrets / seen）。
        let alive: BTreeSet<EntityId> = obs.entities.iter().map(|e| e.id).collect();
        self.facings.retain(&alive);
        self.turrets.retain(&alive);
        self.seen.retain(|id| alive.contains(id));

        // 朝向 / 炮塔（渲染用缓存）：
        // - 有攻击目标 → 炮塔朝目标（即使正在移动，攻击优先）；
        // - 无攻击目标但本帧在移动 → 炮塔朝移动方向；
        // - 静止且未攻击 → 保持上一次炮塔朝向。
        for e in &obs.entities {
            let (body_dir, moved) = self.facings.observe_motion(e.id, e.pos_x, e.pos_y);
            let aim = e
                .attack_target
                .and_then(|tid| obs.entities.iter().find(|t| t.id == tid))
                .map(|t| protocol::facing8(t.pos_x - e.pos_x, t.pos_y - e.pos_y))
                .or(e.turret)
                .or_else(|| if moved { Some(body_dir) } else { None });
            self.turrets.observe(e.id, aim);
        }

        // 开火特效：本帧冷却重置 → 生成曳光弹/枪口焰事件。
        self.shot_fx
            .retain(|f| obs.tick < f.tick.saturating_add(SHOT_FX_TICKS));
        let mut new_shots: Vec<ShotFx> = Vec::new();
        for e in &obs.entities {
            let Some(def) = rules.items.get(&e.kind) else { continue };
            let Some(weapon) = def.weapon.as_ref() else { continue };
            let prev_cd = self.prev_cd.get(&e.id).copied();
            if !fired_this_tick(prev_cd, e, weapon.cooldown_ticks) {
                continue;
            }
            let from = entity_center(rules, e);
            let to = e
                .attack_target
                .and_then(|tid| {
                    obs.entities
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| entity_center(rules, t))
                        .or_else(|| self.prev_pos.get(&tid).copied())
                })
                .unwrap_or_else(|| {
                    let (dx, dy) = dir_vec(self.turrets.peek(e.id));
                    let reach = (weapon.range as f32 * 0.85).max(1.0);
                    (from.0 + dx * reach, from.1 + dy * reach)
                });
            new_shots.push(ShotFx {
                from_id: e.id,
                owner: e.owner,
                from,
                to,
                heavy: weapon.damage >= 30,
                tick: obs.tick,
            });
        }
        self.shot_fx.extend(new_shots);
        self.prev_cd = obs
            .entities
            .iter()
            .map(|e| (e.id, e.attack_cooldown))
            .collect();
        self.prev_pos = obs
            .entities
            .iter()
            .map(|e| (e.id, entity_center(rules, e)))
            .collect();

        // 新出现的己方实体（EVA：建筑完工 / 单位就绪）。
        let mut new_own = Vec::new();
        for e in &obs.entities {
            if self.seen.insert(e.id) && e.owner == my_slot {
                new_own.push((e.id, e.kind));
            }
        }

        // 威胁圈：敌方武装单位进入己方任意实体 THREAT_RADIUS 格内（分桶查询）。
        let threats = threat_ids(&obs.entities, my_slot, rules);
        let fresh_threat = threats.difference(&self.threat_ids).next().is_some();
        self.threat_ids = threats.clone();

        // 掉血 / 基地遭袭 / 消失实体。
        let damaged = damaged_own_buildings(&self.prev_hp, &obs.entities, my_slot, rules);
        let base_attacked = !damaged.is_empty();
        let any_damaged = obs.entities.iter().any(|e| {
            self.prev_hp
                .get(&e.id)
                .map(|&old| e.hp < old)
                .unwrap_or(false)
        });
        let cur_meta: BTreeMap<EntityId, (PlayerId, bool)> = obs
            .entities
            .iter()
            .map(|e| {
                let is_cy = rules
                    .items
                    .get(&e.kind)
                    .map(|d| d.is_conyard)
                    .unwrap_or(false);
                (e.id, (e.owner, is_cy))
            })
            .collect();
        let disappeared = self
            .prev_meta
            .iter()
            .filter(|(id, _)| !cur_meta.contains_key(id))
            .map(|(id, &(owner, is_cy))| (*id, owner, is_cy))
            .collect();
        self.prev_meta = cur_meta;
        self.prev_hp.clear();
        for e in &obs.entities {
            self.prev_hp.insert(e.id, e.hp);
        }

        FrameEvents {
            new_own,
            threats,
            fresh_threat,
            base_attacked,
            any_damaged,
            disappeared,
        }
    }
}

/// 本帧相对上一帧**掉血**的己方建筑 id（单位掉血不算；新建/修理/敌方不算）。
pub fn damaged_own_buildings(
    prev: &BTreeMap<u64, i64>,
    cur: &[EntityView],
    my_slot: PlayerId,
    rules: &Ruleset,
) -> BTreeSet<u64> {
    let mut out = BTreeSet::new();
    for e in cur {
        if e.owner != my_slot {
            continue;
        }
        let is_building = rules
            .items
            .get(&e.kind)
            .map(|d| d.is_structure())
            .unwrap_or(false);
        if !is_building {
            continue;
        }
        if let Some(&old) = prev.get(&e.id) {
            if e.hp < old {
                out.insert(e.id);
            }
        }
    }
    out
}

/// 播报节流：从未播过，或距上次播报 ≥ `cooldown` 秒才允许再次播报。
pub fn should_announce(last: Option<f64>, now: f64, cooldown: f64) -> bool {
    match last {
        None => true,
        Some(t) => now - t >= cooldown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ruleset::ItemCategory;

    fn rules() -> Ruleset {
        use engine::ruleset::ItemDef;
        let mk = |cat: ItemCategory| ItemDef {
            footprint: (1, 1),
            hp: 1000,
            cost: 100,
            power: 0,
            can_deploy: false,
            produces_conyard: false,
            is_conyard: false,
            category: cat,
            produces: None,
            build_time: 10,
            speed: if cat == ItemCategory::Building { 0 } else { 5 },
            weapon: None,
            armor_permille: 1000,
            is_refinery: false,
            mine_ore: None,
            requires: None,
        };
        let mut items = BTreeMap::new();
        items.insert(1u32, mk(ItemCategory::Vehicle));
        items.insert(2u32, mk(ItemCategory::Building));
        Ruleset { items, ..Ruleset::default() }
    }

    fn e(id: u64, owner: u8, kind: u32, hp: i64) -> EntityView {
        EntityView {
            id,
            owner,
            kind,
            pos_x: 0,
            pos_y: 0,
            hp,
            repairing: false,
            primary: false,
            constructing: None,
            turret: None,
            attack_target: None,
            attack_cooldown: 0,
        }
    }

    #[test]
    fn test_damaged_own_unit_not_reported() {
        let r = rules();
        let mut prev = BTreeMap::new();
        prev.insert(1u64, 100i64);
        assert!(damaged_own_buildings(&prev, &[e(1, 0, 1, 90)], 0, &r).is_empty());
    }

    #[test]
    fn test_damaged_own_building_reported() {
        let r = rules();
        let mut prev = BTreeMap::new();
        prev.insert(2u64, 100i64);
        let got = damaged_own_buildings(&prev, &[e(2, 0, 2, 70)], 0, &r);
        assert_eq!(got, BTreeSet::from([2]));
    }

    #[test]
    fn test_damaged_enemy_building_not_reported() {
        let r = rules();
        let mut prev = BTreeMap::new();
        prev.insert(2u64, 100i64);
        assert!(damaged_own_buildings(&prev, &[e(2, 1, 2, 70)], 0, &r).is_empty());
    }

    #[test]
    fn test_repaired_building_not_reported() {
        let r = rules();
        let mut prev = BTreeMap::new();
        prev.insert(2u64, 100i64);
        assert!(damaged_own_buildings(&prev, &[e(2, 0, 2, 120)], 0, &r).is_empty());
    }

    #[test]
    fn test_new_building_not_reported() {
        let r = rules();
        let prev = BTreeMap::new();
        assert!(damaged_own_buildings(&prev, &[e(2, 0, 2, 50)], 0, &r).is_empty());
    }

    #[test]
    fn test_base_attack_throttle() {
        assert!(should_announce(None, 0.0, 5.0));
        assert!(!should_announce(Some(10.0), 14.0, 5.0), "间隔 4 秒节流");
        assert!(should_announce(Some(10.0), 16.0, 5.0), "间隔 6 秒允许");
    }

    fn map4() -> MapData {
        MapData {
            w: 4,
            h: 4,
            walk: vec![1; 16],
            build: vec![1; 16],
            ore: vec![0; 16],
            ore_regen_per_tick: 0,
            initial: Vec::new(),
        }
    }

    fn obs_t(entities: Vec<EntityView>) -> protocol::Observation {
        protocol::Observation {
            tick: 0,
            you: 0,
            entities,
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

    fn e_at(id: u64, owner: u8, kind: u32, x_cells: f32, y_cells: f32) -> EntityView {
        let mut v = e(id, owner, kind, 1000);
        v.pos_x = (x_cells * COORD_SCALE as f32) as i64;
        v.pos_y = (y_cells * COORD_SCALE as f32) as i64;
        v
    }

    fn armed_rules() -> Ruleset {
        use engine::ruleset::{ItemDef, WeaponDef};
        let mut r = rules();
        let mut v = r.items.get(&1).unwrap().clone();
        // 简化武器字段：只要 is_some 即可被判定为武装单位。
        v.weapon = Some(WeaponDef { damage: 1, range: 4, cooldown_ticks: 10 });
        r.items.insert(3u32, ItemDef { category: ItemCategory::Vehicle, ..v });
        r
    }

    #[test]
    fn test_retain_drops_dead_from_facings_turrets_seen() {
        let r = rules();
        let m = map4();
        let mut cache = ObsCache::new(&m);
        let mut a = e(1, 0, 2, 1000);
        a.pos_x = 1 * COORD_SCALE;
        let mut b = e_at(2, 1, 1, 3.0, 3.0);
        b.turret = Some(2);
        let mut o = obs_t(vec![a.clone(), b.clone()]);
        o.tick = 1;
        cache.on_new_obs(&o, &r, 0);
        assert!(cache.facings.len() >= 2);
        assert_eq!(cache.turrets.len(), 1);
        assert!(cache.seen.contains(&2));
        // 下一帧实体 2 消失：facings/turrets/seen 同步清理。
        o.tick = 2;
        o.entities = vec![a];
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.facings.len(), 1, "死实体的朝向应被清理");
        assert_eq!(cache.turrets.len(), 0, "死实体的炮塔朝向应被清理");
        assert!(!cache.seen.contains(&2), "死实体从 seen 移除");
        assert!(cache.seen.contains(&1));
    }

    #[test]
    fn test_turret_follows_movement_and_attack_overrides() {
        let r = armed_rules(); // kind 3 带武器车辆
        let m = map4();
        let mut cache = ObsCache::new(&m);
        let mut tank = e_at(3, 0, 3, 1.0, 1.0);
        let enemy = e_at(2, 1, 2, 2.0, 5.0); // 正南方向

        // tick1：静止未攻击 → 默认/保持。
        let mut o = obs_t(vec![tank.clone(), enemy.clone()]);
        o.tick = 1;
        cache.on_new_obs(&o, &r, 0);
        let d1 = cache.turrets.peek(3);

        // tick2：向东移动且未攻击 → 炮塔朝移动方向（东=0）。
        tank.pos_x = 2 * COORD_SCALE;
        let mut o = obs_t(vec![tank.clone(), enemy.clone()]);
        o.tick = 2;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.turrets.peek(3), 0, "移动且未攻击：炮塔朝移动方向（东）");

        // tick3：向南移动且未攻击 → 炮塔朝南（2）。
        tank.pos_y = 2 * COORD_SCALE;
        let mut o = obs_t(vec![tank.clone(), enemy.clone()]);
        o.tick = 3;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.turrets.peek(3), 2, "移动方向改为南：炮塔跟着朝南");

        // tick4：向东移动过程中攻击（目标在南侧）→ 炮塔朝攻击方向（南），不是移动方向。
        tank.pos_x = 3 * COORD_SCALE;
        tank.attack_target = Some(2);
        let mut o = obs_t(vec![tank.clone(), enemy.clone()]);
        o.tick = 4;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.turrets.peek(3), 2, "移动中被攻击目标覆盖：炮塔朝目标（南）");

        // tick5：停止攻击、向东移动 → 炮塔回到移动方向（东=0）。
        tank.attack_target = None;
        tank.pos_x = 4 * COORD_SCALE;
        let mut o = obs_t(vec![tank.clone(), enemy.clone()]);
        o.tick = 5;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.turrets.peek(3), 0, "脱战移动：炮塔回到移动方向（东）");

        // tick6：静止且未攻击 → 保持上次朝向（东=0），不跳回固定值。
        let mut o = obs_t(vec![tank, enemy]);
        o.tick = 6;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.turrets.peek(3), 0, "静止未攻击保持上次朝向");
        assert_eq!(d1, 0, "初始静止默认朝向东");
    }

    #[test]
    fn test_shot_fx_and_turret_aim_follow_attack_target() {
        let r = armed_rules(); // kind 3: weapon damage 1, range 4, cooldown 10
        let m = map4();
        let mut cache = ObsCache::new(&m);
        let mut shooter = e_at(3, 0, 3, 1.0, 1.0);
        shooter.attack_target = Some(2);
        shooter.attack_cooldown = 10; // 首帧且冷却已满 + 有目标 → 判定开火
        let target = e_at(2, 1, 2, 3.0, 1.0);
        let mut o = obs_t(vec![shooter.clone(), target.clone()]);
        o.tick = 1;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.shot_fx.len(), 1, "冷却满且刚开火应生成开火特效");
        let fx = &cache.shot_fx[0];
        assert_eq!(fx.from_id, 3);
        assert_eq!(fx.from, (1.5, 1.5), "射手中心（1×1 格）");
        assert_eq!(fx.to, (3.5, 1.5), "目标中心：攻击目标位置");
        assert!(!fx.heavy, "轻武器 = 细曳光弹");
        assert_eq!(cache.turrets.peek(3), 0, "目标在东侧 → 炮塔朝东");

        // 下一帧冷却递减：不重复生成开火事件，旧特效保留（淡出中）。
        shooter.attack_cooldown = 9;
        let mut o = obs_t(vec![shooter.clone(), target.clone()]);
        o.tick = 2;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.shot_fx.len(), 1, "递减帧不重复开火");
        assert_eq!(cache.turrets.peek(3), 0);

        // 目标移到南侧：即使没开火，炮塔朝向跟随目标实时转动。
        let mut target_south = target.clone();
        target_south.pos_x = 1 * COORD_SCALE;
        target_south.pos_y = 3 * COORD_SCALE;
        shooter.attack_cooldown = 8;
        let mut o = obs_t(vec![shooter.clone(), target_south]);
        o.tick = 3;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.turrets.peek(3), 2, "目标在南侧 → 炮塔转向南");

        // 冷却重置 → 新开火事件；3 tick 前的旧特效已淡出清理。
        shooter.attack_cooldown = 10;
        let mut o = obs_t(vec![shooter.clone(), target]);
        o.tick = 4;
        cache.on_new_obs(&o, &r, 0);
        assert_eq!(cache.shot_fx.len(), 1, "旧特效过期，只剩新开火");
        assert_eq!(cache.shot_fx[0].tick, 4);
    }

    #[test]
    fn test_threat_bucketing_matches_bruteforce() {
        let r = armed_rules();
        let scale = COORD_SCALE as f32;
        let mine = vec![
            e_at(1, 0, 2, 8.0, 8.0),   // 恰在桶边界
            e_at(2, 0, 2, 31.5, 17.2),
            e_at(3, 0, 2, 60.0, 60.0),
        ];
        let mut ents = mine.clone();
        // 近/边界/远/非武装/己方敌方混合。
        ents.push(e_at(10, 1, 3, 16.0, 8.0)); // 距 mine1 恰 8 → 报
        ents.push(e_at(11, 1, 3, 16.01, 8.0)); // 略超 8 → 不报
        ents.push(e_at(12, 1, 3, 0.0, 0.0)); // 桶 0,0 远 → 不报（mine1 在桶 1,1? 8/8=1）
        ents.push(e_at(13, 1, 3, 39.0, 17.2)); // mine2 近
        ents.push(e_at(14, 1, 3, 68.0, 60.0)); // mine3 近
        ents.push(e_at(15, 1, 1, 8.0, 8.0)); // 非武装
        ents.push(e_at(16, 0, 3, 8.0, 8.0)); // 己方武装不算威胁
        let got = threat_ids(&ents, 0, &r);
        // 朴素 O(敌×己) 对拍。
        let mut want = BTreeSet::new();
        for e in ents.iter().filter(|e| e.owner != 0) {
            if !r.items.get(&e.kind).map(|d| d.weapon.is_some()).unwrap_or(false) {
                continue;
            }
            let (ex, ey) = (e.pos_x as f32 / scale, e.pos_y as f32 / scale);
            let near = ents.iter().filter(|m| m.owner == 0).any(|m| {
                let (mx, my) = (m.pos_x as f32 / scale, m.pos_y as f32 / scale);
                (ex - mx).hypot(ey - my) <= THREAT_RADIUS
            });
            if near {
                want.insert(e.id);
            }
        }
        assert_eq!(got, want);
        assert!(got.contains(&10), "恰在 8 格边界应报");
        assert!(!got.contains(&11), "8.01 格不报");
        assert!(got.contains(&13) && got.contains(&14));
        assert!(!got.contains(&15) && !got.contains(&16));
    }

    #[test]
    fn test_ore_cache_keeps_last_on_empty_frame() {
        let r = rules();
        let m = map4();
        let mut cache = ObsCache::new(&m);
        let mut full = obs_t(vec![]);
        full.tick = 20;
        full.ore_tick = 20;
        full.ore = vec![
            protocol::OreCellView { x: 1, y: 0, amount: 50 },
            protocol::OreCellView { x: 2, y: 1, amount: 70 },
        ];
        cache.on_new_obs(&full, &r, 0);
        assert_eq!(cache.ore_now[1], 50);
        assert_eq!(cache.ore_now[1 * 4 + 2], 70);
        assert_eq!(cache.ore_tick, 20);

        // 空 `ore` 帧：沿用上次缓存，不把矿清零。
        let mut empty = obs_t(vec![]);
        empty.tick = 21;
        empty.ore_tick = 20;
        cache.on_new_obs(&empty, &r, 0);
        assert_eq!(cache.ore_now[1], 50, "空帧沿用上次矿量");
        assert_eq!(cache.ore_now[1 * 4 + 2], 70);
        assert_eq!(cache.ore_tick, 20, "最近全量 tick 不变");

        // 下一次全量：更新并清掉已采空的格。
        let mut next = obs_t(vec![]);
        next.tick = 40;
        next.ore_tick = 40;
        next.ore = vec![protocol::OreCellView { x: 1, y: 0, amount: 12 }];
        cache.on_new_obs(&next, &r, 0);
        assert_eq!(cache.ore_now[1], 12);
        assert_eq!(cache.ore_now[1 * 4 + 2], 0, "全量帧里缺席的格归零");
        assert_eq!(cache.ore_tick, 40);

        // 全量为空（矿已采光）：ore_tick == tick 也算全量帧，应清空缓存。
        let mut drained = obs_t(vec![]);
        drained.tick = 60;
        drained.ore_tick = 60;
        drained.ore = Vec::new();
        cache.on_new_obs(&drained, &r, 0);
        assert_eq!(cache.ore_now[1], 0, "空的全量帧清掉已采空的矿");
        assert_eq!(cache.ore_tick, 60);
        // 随后的空帧仍沿用（全 0）。
        let mut empty2 = obs_t(vec![]);
        empty2.tick = 61;
        empty2.ore_tick = 60;
        cache.on_new_obs(&empty2, &r, 0);
        assert_eq!(cache.ore_tick, 60);
    }

    #[test]
    fn test_on_new_obs_runs_once_per_tick() {
        let r = rules();
        let m = map4();
        let mut cache = ObsCache::new(&m);
        let mut o = obs_t(vec![e(1, 0, 2, 1000)]);
        o.tick = 7;
        let first = cache.on_new_obs(&o, &r, 0);
        assert_eq!(first.new_own, vec![(1, 2)], "首次观察生成本方实体事件");
        assert!(!first.is_empty());
        let second = cache.on_new_obs(&o, &r, 0);
        assert_eq!(second, FrameEvents::default(), "同一 tick 第二次调用返回空事件");
        o.tick = 8;
        let mut o2 = o.clone();
        o2.entities.push(e(2, 0, 1, 1000));
        let third = cache.on_new_obs(&o2, &r, 0);
        assert_eq!(third.new_own, vec![(2, 1)], "新 tick 正常差分");
    }
}

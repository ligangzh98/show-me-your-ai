//! Task 15：战斗与伤害定点结算（`Attack` 指令接线 + `tick_combat` 交战循环）。
//!
//! 用例（brief + 决议 ①②③④⑤）：
//! 1. `test_cooldown_fires_every_n_ticks`（决议 ⑤）：冷却节奏精确——
//!    `cooldown_ticks = 3` 恰 3 tick 一发（第 1/4/7 次 `tick_combat` 各一发），
//!    单发伤害 = `damage × armor_permille / 1000` trunc（3 × 750‰ → 2）；
//!    `cooldown_ticks = 1` = 每 tick 一发。
//! 2. `test_death_cleans_attack_references`（决议 ④，确定性红线）：目标死亡 →
//!    全表 `attack_target` 引用清理 + 追击 `move_target` 解除（防悬空指针）；
//!    目标丢失（id 不存在）同规。
//! 3. `test_kill_production_building_refunds_queue_through_tick_combat`（Task 12
//!    硬纪律测试钉）：`tick_combat` 杀生产建筑 → **实体移除之前**
//!    `on_building_destroyed` → 队列取消 + 按剩余进度退款到账（顺序反了退款
//!    读不到实体，金额精确钉死）。
//! 4. `test_attack_command_engages_chases_and_fires`（决议 ①③）：`Attack` 真链路
//!    ——① 设攻击目标、② 同 tick 起追击（复用 `step_movement` 路径）、进射程
//!    站桩开火（护甲减伤精确 2）。
//! 5. `test_stop_and_move_clear_attack_target`（决议 ①）：`Stop`/`Move` 清攻击
//!    目标（与 `move_target` 并列的权威字段口径）。
//! 6. `test_ruleset_combat_fields_validation_and_hash`（决议 ②）：`from_toml`
//!    校验战斗字段非负（damage/range/armor_permille；cooldown 由 u64 类型保证）；
//!    `armor_permille` 入 `ruleset_hash`。
//! 7. `test_combat_runs_deterministic_per_tick_hashes`：同 seed 两跑逐 tick 状态
//!    哈希全等（战斗不引入非确定性）。
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`/`VecDeque`，时间只用逻辑 tick。

use std::collections::BTreeMap;

use engine::{
    apply_enqueue, settle_power, tick_combat, tick_production, CommandKind,
    Engine, EngineConfig, Entity, EntityId, Fixed, GridPos, InitialEntity, ItemCategory, ItemId,
    MapData, MapState, MoveIntegrator, PlayerCommand, PlayerId, PlayerState, RngState, Ruleset,
    RulesetError, Session, WorldState, COORD_SCALE,
};

/// 战斗夹具规则表：gunner（伤害 3 / 射程 2 / 冷却 3）、sitting_duck（护甲 750‰）、
/// barracks（produces = infantry）、infantry（造价 200）、killer（伤害 1000 /
/// 射程 5 / 冷却 1，一发致死位）。
const RULES_TOML: &str = r#"
build_radius = 8
max_queue_per_category = 100
production_rate_permille = 4000
[[items]]
id = 1
name = "gunner"
build_time = 1
footprint = [1, 1]
hp = 100
cost = 0
power = 0
category = "vehicle"
speed = 1024
weapon = { damage = 3, range = 2, cooldown_ticks = 3 }

[[items]]
id = 2
name = "sitting_duck"
build_time = 1
footprint = [1, 1]
hp = 1000
cost = 0
power = 0
category = "vehicle"
speed = 0
armor_permille = 750

[[items]]
id = 3
name = "barracks"
build_time = 1
footprint = [2, 2]
hp = 800
cost = 500
power = 0
category = "building"
produces = "infantry"
speed = 0

[[items]]
id = 4
name = "infantry"
build_time = 1
footprint = [1, 1]
hp = 125
cost = 200
power = 0
category = "infantry"
speed = 102

[[items]]
id = 5
name = "killer"
build_time = 1
footprint = [1, 1]
hp = 100
cost = 0
power = 0
category = "vehicle"
speed = 0
weapon = { damage = 1000, range = 5, cooldown_ticks = 1 }

[[items]]
id = 6
name = "bunker"
build_time = 1
footprint = [1, 1]
hp = 650
cost = 500
power = 0
category = "building"
speed = 0
weapon = { damage = 14, range = 5, cooldown_ticks = 10 }

[[items]]
id = 7
name = "sniper_tower"
build_time = 1
footprint = [1, 1]
hp = 500
cost = 0
power = 0
category = "building"
speed = 0
weapon = { damage = 1, range = 6, cooldown_ticks = 5 }

[[items]]
id = 8
name = "short_turret"
build_time = 1
footprint = [1, 1]
hp = 500
cost = 0
power = 0
category = "building"
speed = 0
weapon = { damage = 3, range = 2, cooldown_ticks = 3 }
"#;

const GUNNER: ItemId = 1;
const DUCK: ItemId = 2;
const BARRACKS: ItemId = 3;
const INFANTRY: ItemId = 4;
const KILLER: ItemId = 5;
const ARMED_BUNKER: ItemId = 6;
const SNIPER_TOWER: ItemId = 7;
const SHORT_TURRET: ItemId = 8;

fn rules() -> Ruleset {
    Ruleset::from_toml(RULES_TOML).expect("战斗夹具规则表应可加载")
}

/// 实体构造（「其它」类：`deploy`/`miner` 均 `None`；战斗态显式给定）。
fn ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64, hp: i64) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy: None,
        miner: None,
    }
}

fn world(entities: Vec<Entity>) -> WorldState {
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds: 1_000 });
    players.insert(1, PlayerState { funds: 1_000 });
    WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities: entities.into_iter().map(|e| (e.id, e)).collect(),
        map: MapState::new(8, 8, vec![1; 64], BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 100,
    }
}

/// 规约（brief Step 1 + 决议 ⑤）：冷却节奏精确——`cooldown_ticks = 3` 恰 3 tick
/// 一发（开火置冷却 3、交战中每 tick 递减 1、归零方可再开火），单发护甲减伤
/// trunc 精确 2；`cooldown_ticks = 1` = 每 tick 一发。
#[test]
fn test_cooldown_fires_every_n_ticks() {
    let r = rules();
    // (0,0) 与 (1,0) 格距 1 ≤ 射程 2：全程站桩对射。
    let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, 1, 0, 1_000)]);
    w.entities.get_mut(&1).unwrap().attack_target = Some(2);

    let mut hp = vec![w.entities[&2].hp];
    let mut cooldowns = Vec::new();
    for _ in 0..7 {
        tick_combat(&mut w, &r);
        hp.push(w.entities[&2].hp);
        cooldowns.push(w.entities[&1].attack_cooldown);
    }
    assert_eq!(
        hp,
        vec![1_000, 998, 998, 998, 996, 996, 996, 994],
        "冷却 3 tick 恰一发；单发 = 3 × 750‰ = 2.25 → trunc 2"
    );
    assert_eq!(cooldowns, vec![3, 2, 1, 3, 2, 1, 3], "开火置冷却 N、交战中每 tick 递减 1、归零再开火");

    // cooldown_ticks = 1：每 tick 一发（killer 1000 × 750‰ = 750/发，两发致死）。
    let mut w = world(vec![ent(1, 0, KILLER, 0, 0, 100), ent(2, 1, DUCK, 1, 0, 1_000)]);
    w.entities.get_mut(&1).unwrap().attack_target = Some(2);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&2].hp, 250, "冷却 1 = 每 tick 一发，首 tick 即开火");
    tick_combat(&mut w, &r);
    assert!(!w.entities.contains_key(&2), "第二发致死（hp ≤ 0 → 移除）");
}

/// 防御建筑：带武器的 building 自动索敌并在射程内原地开火；不追击射程外敌人。
#[test]
fn test_armed_building_fires_in_place_and_does_not_chase() {
    let r = rules();
    // 碉堡 (5,5) 射程 5；敌方步兵在 (8,5) 格距 3，自动索敌后开火。
    let mut w = world(vec![
        ent(1, 0, ARMED_BUNKER, 5, 5, 650),
        ent(2, 1, INFANTRY, 8, 5, 200),
    ]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&2].hp, 186, "首 tick 自动开火：14 伤害 → 200-14");
    assert!(w.entities[&1].attack_target == Some(2), "建筑自动锁定射程内敌人");
    assert_eq!((w.entities[&1].pos_x, w.entities[&1].pos_y), (Fixed(5 * COORD_SCALE), Fixed(5 * COORD_SCALE)), "建筑不移动");

    // 敌方在射程外：建筑不索敌、不造成伤害、不移动。
    let mut w = world(vec![
        ent(1, 0, ARMED_BUNKER, 1, 1, 650),
        ent(2, 1, INFANTRY, 7, 7, 200),
    ]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&2].hp, 200, "射程外不受击");
    assert_eq!(w.entities[&1].attack_target, None, "不锁定射程外目标");
    assert_eq!((w.entities[&1].pos_x, w.entities[&1].pos_y), (Fixed(COORD_SCALE), Fixed(COORD_SCALE)), "建筑不追击");
}

/// 规约（决议 ④，确定性红线）：目标死亡/丢失 → 死亡实体的 `attack_target`
/// 引用全表清理、追击 `move_target` 解除（防悬空指针）。
#[test]
fn test_death_cleans_attack_references() {
    let r = rules();
    // chaser(3) 射程外追击目标(2)（tick 内先置追击 move_target）；killer(4)
    // 射程内随后一发致死（750 ≥ hp 500）——死亡清理必须回头清掉 chaser 的引用。
    let mut w = world(vec![
        ent(2, 1, DUCK, 5, 0, 500),
        ent(3, 0, GUNNER, 0, 0, 100),
        ent(4, 0, KILLER, 4, 0, 100),
    ]);
    w.entities.get_mut(&3).unwrap().attack_target = Some(2);
    w.entities.get_mut(&4).unwrap().attack_target = Some(2);

    tick_combat(&mut w, &r);
    assert!(!w.entities.contains_key(&2), "目标被击毁移除");
    let chaser = &w.entities[&3];
    assert_eq!(chaser.attack_target, None, "死亡实体的攻击目标引用必须清理（防悬空）");
    assert_eq!(chaser.move_target, None, "追击移动目标随交战解除（防悬空）");
    assert_eq!(w.entities[&4].attack_target, None, "开火者的交战同样解除");

    // 目标丢失（id 不存在）同规：解除交战（清攻击目标 + 追击移动目标）。
    let mut w = world(vec![ent(3, 0, GUNNER, 0, 0, 100)]);
    w.entities.get_mut(&3).unwrap().attack_target = Some(999);
    w.entities.get_mut(&3).unwrap().move_target = Some(GridPos { x: 5, y: 0 });
    tick_combat(&mut w, &r);
    let e = &w.entities[&3];
    assert_eq!(e.attack_target, None, "目标丢失必须清攻击目标");
    assert_eq!(e.move_target, None, "目标丢失必须解除追击");
}

/// 同时结算：双方同一 tick 互相击毁时都死（先死者的还击也生效，不产生先手优势）。
#[test]
fn test_simultaneous_fire_both_sides_die() {
    let r = rules();
    // killer 射程 5 / 伤害 1000 / 冷却 1，两辆互相瞄准，初始冷却 0 → 同 tick 各打一发。
    let mut w = world(vec![ent(1, 0, KILLER, 1, 1, 100), ent(2, 1, KILLER, 3, 1, 100)]);
    w.entities.get_mut(&1).unwrap().attack_target = Some(2);
    w.entities.get_mut(&2).unwrap().attack_target = Some(1);
    tick_combat(&mut w, &r);
    assert!(
        !w.entities.contains_key(&1) && !w.entities.contains_key(&2),
        "同 tick 互射：双方都该死（旧顺序结算会留下低 id 一方）"
    );
}

/// 有序攻击的「顺手还击」：追远处目标时，射程内出现路过的敌军 → 先站桩打它，
/// 原攻击目标保持；近敌走开/死亡后继续追原目标（否则两军会互相穿过、只拆建筑）。
#[test]
fn test_ordered_attack_fires_on_nearby_enemy_and_keeps_target() {
    let r = rules();
    // gunner 在 (1,1)，原目标 duck 在 (7,7)（远），路过 duck 在 (2,1)（射程 2 内）。
    let mut w = world(vec![
        ent(1, 0, GUNNER, 1, 1, 100),
        ent(2, 1, DUCK, 7, 7, 1000),
        ent(3, 1, DUCK, 2, 1, 1000),
    ]);
    w.entities.get_mut(&1).unwrap().attack_target = Some(2);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&3].hp, 998, "先打射程内的路过敌军（3 × 750‰ → 2）");
    assert_eq!(w.entities[&2].hp, 1000, "原目标不挨打（够不着）");
    assert_eq!(w.entities[&1].attack_target, Some(2), "原攻击目标保持不变");
    assert_eq!(w.entities[&1].move_target, None, "近敌在射程内 → 站桩，不追击");

    // 近敌消失 → 继续追原目标。
    w.entities.remove(&3);
    w.entities.get_mut(&1).unwrap().attack_cooldown = 0;
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2));
    assert!(w.entities[&1].move_target.is_some(), "无近敌时继续追原目标");
}

/// 守备自动索敌：空闲（无移动指令）且有武器的单位，自动锁定**射程内**最近的
/// 敌方实体并在同 tick 开火；**不追击**——目标在射程外时完全不理会（也不移动）。
#[test]
fn test_idle_unit_auto_acquires_and_fires() {
    let r = rules();
    // gunner 射程 2；敌方 sitting_duck（无武器）在切比雪夫距离 2。
    let mut w = world(vec![ent(1, 0, 1, 1, 1, 100), ent(2, 1, 2, 3, 1, 1000)]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2), "空闲守军自动索敌");
    assert!(w.entities[&2].hp < 1000, "进入射程即同 tick 开火（hp={}）", w.entities[&2].hp);

    // 射程外 1 格 → 不锁定（守备不追击，因此没有「索敌半径」这一说）。
    let mut w = world(vec![ent(1, 0, 1, 1, 1, 100), ent(2, 1, 2, 1, 4, 1000)]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, None, "射程外不锁定（守备不追击）");
    assert_eq!(w.entities[&1].move_target, None, "守备单位不得移动");

    // 目标走进射程 → 锁定并开火；随后走出射程 → 放弃目标，**位置不变**。
    let mut w = world(vec![ent(1, 0, 1, 1, 1, 100), ent(2, 1, 2, 3, 1, 1000)]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2), "射程内自动锁定");
    assert!(w.entities[&1].auto_attack, "标记为守备自动目标");
    // 敌人后退到射程外
    w.entities.get_mut(&2).unwrap().pos_x = Fixed(9 * COORD_SCALE);
    tick_combat(&mut w, &r);
    let u = &w.entities[&1];
    assert_eq!(u.attack_target, None, "目标走出射程 → 放弃（不追击）");
    assert_eq!(u.move_target, None, "绝不产生追击移动");
    assert_eq!(u.pos_x, Fixed(1 * COORD_SCALE), "站位不变");
}

/// 自动索敌的边界：**移动指令不被覆盖**（移动中可还击但保留移动）、
/// **显式目标不被覆盖**、等距取最小 id（确定性）。
#[test]
fn test_auto_acquire_keeps_move_orders_and_tie_break() {
    let r = rules();
    // 有移动指令 → 仍然自动索敌/开火，但**不打断移动**。
    let mut w = world(vec![ent(1, 0, 1, 1, 1, 100), ent(2, 1, 2, 3, 1, 1000)]);
    w.entities.get_mut(&1).unwrap().move_target = Some(GridPos { x: 0, y: 7 });
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2), "移动中的单位也可以自动索敌");
    assert_eq!(
        w.entities[&1].move_target,
        Some(GridPos { x: 0, y: 7 }),
        "自动索敌不打断移动"
    );
    assert!(w.entities[&2].hp < 1_000, "移动中同 tick 还击");

    // 已有显式攻击目标 → 不覆盖。
    let mut w = world(vec![
        ent(1, 0, 1, 1, 1, 100),
        ent(2, 1, 2, 3, 1, 1000),
        ent(3, 1, 2, 2, 2, 1000),
    ]);
    w.entities.get_mut(&1).unwrap().attack_target = Some(3);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(3), "显式 Attack 永远优先");

    // 等距两个敌人 → 取较小 id（2 而非 3）。
    let mut w = world(vec![
        ent(1, 0, 1, 2, 2, 100),
        ent(3, 1, 2, 3, 2, 1000),
        ent(2, 1, 2, 2, 3, 1000),
    ]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2), "等距取最小 EntityId");
}

/// 移动中的单位也能还击：有武器 + 正在移动 + 无攻击目标 → 锁定射程内敌人并开火，
/// **不打断移动**（位置继续朝 move_target 前进，`auto_attack` 标记为守备目标）。
#[test]
fn test_moving_unit_fires_while_moving_and_keeps_move_order() {
    let r = rules();
    let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, 2, 0, 1_000)]);
    w.entities.get_mut(&1).unwrap().move_target = Some(GridPos { x: 7, y: 0 });
    let mut e = Engine::new_with_world(EngineConfig::default(), w, map(), r)
        .expect("预置世界应可开局");
    e.step();
    let u = &e.world().entities[&1];
    assert_eq!(u.attack_target, Some(2), "移动中的单位也应自动索敌");
    assert!(u.auto_attack, "标记为守备自动目标（不追击）");
    assert_eq!(u.move_target, Some(GridPos { x: 7, y: 0 }), "自动索敌不得打断移动指令");
    assert_eq!(u.pos_x, Fixed(COORD_SCALE), "移动照常推进（1 格/tick）");
    assert_eq!(e.world().entities[&2].hp, 998, "移动中同 tick 开火（3 × 750‰ → 2）");
}

/// 移动中单位的自动目标死亡：只清攻击目标，保留移动指令（不被死亡清理取消）。
#[test]
fn test_moving_auto_target_death_keeps_move_order() {
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, DUCK, 2, 0, 500),
        ent(3, 0, KILLER, 1, 0, 100),
    ]);
    w.entities.get_mut(&1).unwrap().move_target = Some(GridPos { x: 7, y: 0 });
    // 模拟「上一 tick 已自动索敌」的移动中单位：显式标记 auto_attack。
    w.entities.get_mut(&1).unwrap().attack_target = Some(2);
    w.entities.get_mut(&1).unwrap().auto_attack = true;
    w.entities.get_mut(&3).unwrap().attack_target = Some(2);
    tick_combat(&mut w, &r);
    assert!(!w.entities.contains_key(&2), "目标被击毁移除");
    let u = &w.entities[&1];
    assert_eq!(u.attack_target, None, "死亡清理清攻击目标");
    assert_eq!(u.move_target, Some(GridPos { x: 7, y: 0 }), "移动指令必须保留");
    assert!(!u.auto_attack, "自动目标标记清掉");
}

/// 移动中单位的目标走出射程：放弃目标但保留移动指令（不追击、不站桩）。
#[test]
fn test_moving_auto_target_out_of_range_keeps_move_order() {
    let r = rules();
    let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, 2, 0, 1_000)]);
    w.entities.get_mut(&1).unwrap().move_target = Some(GridPos { x: 7, y: 0 });
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2), "首 tick 射程内锁定");
    // 敌人走出射程（距离 5 > 2）。
    w.entities.get_mut(&2).unwrap().pos_x = Fixed(5 * COORD_SCALE);
    tick_combat(&mut w, &r);
    let u = &w.entities[&1];
    assert_eq!(u.attack_target, None, "目标走出射程 → 放弃（不追击）");
    assert!(!u.auto_attack, "自动目标标记清掉");
    assert_eq!(u.move_target, Some(GridPos { x: 7, y: 0 }), "移动指令必须保留");
    assert_eq!(u.pos_x, Fixed(0), "tick_combat 不移动；位置由 step_movement 负责");
}

/// 围攻：多个单位打同一目标 → 各自领**不同**的外围槽位，且不站进目标占地。
#[test]
fn test_multi_unit_attack_spreads_slots_outside_target_footprint() {
    let r = rules();
    // 目标 = 兵营（2×2，锚点 (4,4)，占地 4..=5 × 4..=5）；三个枪手在远端。
    let mut w = world(vec![
        ent(1, 0, 1, 0, 0, 100),
        ent(2, 0, 1, 1, 7, 100),
        ent(3, 0, 1, 7, 1, 100),
        ent(9, 1, 3, 4, 4, 1000),
    ]);
    for id in [1, 2, 3] {
        w.entities.get_mut(&id).unwrap().attack_target = Some(9);
    }
    tick_combat(&mut w, &r);

    let slots: Vec<GridPos> = [1, 2, 3]
        .iter()
        .filter_map(|id| w.entities[id].move_target.clone())
        .collect();
    assert_eq!(slots.len(), 3, "三个单位都进入追击");
    // 槽位互不相同（不挤在一格）。
    let uniq: std::collections::BTreeSet<(i32, i32)> =
        slots.iter().map(|c| (c.x, c.y)).collect();
    assert_eq!(uniq.len(), 3, "三单位三个不同槽位: {slots:?}");
    for c in &slots {
        // 不得站进目标占地 4..=5 × 4..=5。
        assert!(
            !(c.x >= 4 && c.x <= 5 && c.y >= 4 && c.y <= 5),
            "槽位不得落在目标占地内: {c:?}"
        );
        // 必须真的在射程内（否则到位也开不了火、会原地干等）。
        let d = (c.x - 4).abs().max((c.y - 4).abs());
        assert!(d <= 2, "槽位必须在射程 2 内: {c:?} d={d}");
    }
    // 追击目标随 tick 稳定（不会因为别人占位而每 tick 抖动换格）。
    let before: Vec<Option<GridPos>> =
        [1, 2, 3].iter().map(|id| w.entities[id].move_target.clone()).collect();
    tick_combat(&mut w, &r);
    let after: Vec<Option<GridPos>> =
        [1, 2, 3].iter().map(|id| w.entities[id].move_target.clone()).collect();
    assert_eq!(before, after, "追击槽位收敛后不抖动");
}

/// 规约（Task 12 硬纪律测试钉）：`tick_combat` 杀生产建筑（`produces` 有值）→
/// **实体移除之前** `on_building_destroyed` → 所产类别队列取消 + 按剩余进度
/// 退款**到账**。顺序反了（先移除再退款）钩子读不到实体、退款为 0——金额
/// 精确 195 就是顺序钉。
#[test]
fn test_kill_production_building_refunds_queue_through_tick_combat() {
    let r = rules();
    // 兵营属席位 0（退款对象）；杀手属席位 1（敌方），避免用友军伤害走捷径。
    let mut w = world(vec![ent(1, 0, BARRACKS, 0, 0, 800), ent(2, 1, KILLER, 1, 0, 100)]);
    w.entities.get_mut(&2).unwrap().attack_target = Some(1);

    // 真链路入队（渐进扣款：入队不扣）→ 5 tick 生产推进（全速 4000‰/tick）。
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("兵营在场（普通建筑放置即完成）应可入队");
    let power = settle_power(&mut w, &r);
    for _ in 0..5 {
        tick_production(&mut w, &r, &power);
    }
    let entry = w.queues[&(0, ItemCategory::Infantry)].front().copied().expect("队首应存在");
    assert_eq!((entry.progress, entry.total), (20_000, 200_000), "全速 5 tick 推进 20000‰");
    assert_eq!(w.players[&0].funds, 980, "5 tick 按进度已付 20（200×20000/200000）");

    // 穿 tick_combat 杀生产建筑：先退款（移除前）再移除。
    tick_combat(&mut w, &r);
    assert!(!w.entities.contains_key(&1), "兵营被击毁移除");
    assert!(!w.queues.contains_key(&(0, ItemCategory::Infantry)), "所产类别队列取消");
    // 渐进扣款：退已付 20 → 980 + 20 = 1000；顺序反了（先移除）钩子读不到实体 → 980。
    assert_eq!(
        w.players[&0].funds,
        1_000,
        "已付退款必须在实体移除前结算（穿 tick_combat；顺序反了为 980）"
    );
}

/// 规约（决议 ①③，`Attack` 真链路）：① 设攻击目标（权威字段）→ ② `tick_combat`
/// 同 tick 起追击（复用 `step_movement` 路径）→ 进射程站桩开火（护甲减伤精确 2、
/// 冷却 3 tick 一发）。
#[test]
fn test_attack_command_engages_chases_and_fires() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    e.submit(
        &seat,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Attack { units: vec![0], target: 1 },
        },
    )
    .expect("指令应入队");
    e.step(); // ① 设攻击目标 → ② tick_combat 起追击 → step_movement 同 tick 起步
    let u = &e.world().entities[&0];
    assert_eq!(u.attack_target, Some(1), "Attack 必须设攻击目标（权威字段、入哈希）");
    assert_eq!(u.pos_x, Fixed(COORD_SCALE), "追击同 tick 起步（1 格/tick）");

    // 追击至 (3,0)（格距 2 ≤ 射程 2）站桩开火：单发 3 × 750‰ → 2，冷却 3 tick 一发。
    // 追击 3 tick 到位（step 2-3 各 1 格），step 4 首发（step 7 再发）。
    let mut hp = Vec::new();
    for _ in 0..8 {
        e.step();
        hp.push(e.world().entities[&1].hp);
    }
    assert_eq!(
        hp,
        vec![1_000, 1_000, 998, 998, 998, 996, 996, 996],
        "进射程站桩开火、护甲减伤 trunc 2、冷却 3 tick 一发"
    );
    let u = &e.world().entities[&0];
    assert_eq!(u.move_target, None, "射程内站桩（清追击移动目标）");
    assert_eq!(u.pos_x, Fixed(3 * COORD_SCALE), "站桩不再位移");
}

/// 规约（决议 ①）：`Stop`/`Move` 清攻击目标（`Attack` 设、其余单位类指令清——
/// 与 `move_target` 并列的权威字段口径）。
///
/// 注意**守备自动索敌**：`Stop` 之后若敌人仍在**射程内**，同 tick 会被自动
/// 重新锁定（停火 ≠ 不还击）。本用例把敌人放在射程之外（距离 7 > 5），
/// 才能验证「显式目标被清掉」这一契约本身。
#[test]
fn test_stop_and_move_clear_attack_target() {
    let r = rules();
    let w = world(vec![ent(1, 0, 1, 0, 0, 100), ent(2, 1, 2, 7, 7, 1000)]);
    let mut e = Engine::new_with_world(EngineConfig::default(), w, map(), r)
        .expect("预置世界应可开局");
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    let cmd = |seq, kind| PlayerCommand { player: 0, seq, tick: 0, kind };

    e.submit(&seat, cmd(1, CommandKind::Attack { units: vec![1], target: 2 })).expect("应入队");
    e.step();
    assert_eq!(e.world().entities[&1].attack_target, Some(2), "Attack 设攻击目标");

    e.submit(&seat, cmd(2, CommandKind::Stop { units: vec![1] })).expect("应入队");
    e.step();
    assert_eq!(e.world().entities[&1].attack_target, None, "Stop 清攻击目标（敌在索敌半径外）");
    assert_eq!(e.world().entities[&1].move_target, None, "Stop 清移动目标");

    e.submit(&seat, cmd(3, CommandKind::Attack { units: vec![1], target: 2 })).expect("应入队");
    e.step();
    assert_eq!(e.world().entities[&1].attack_target, Some(2), "再次 Attack 重新设目标");

    e.submit(&seat, cmd(4, CommandKind::Move { units: vec![1], to: GridPos { x: 6, y: 6 } }))
        .expect("应入队");
    e.step();
    assert_eq!(e.world().entities[&1].attack_target, None, "Move 清攻击目标");
    assert_eq!(e.world().entities[&1].move_target, Some(GridPos { x: 6, y: 6 }), "Move 设移动目标");
}

/// 规约（决议 ②，Task 8 审查 Minor 顺带补上）：`from_toml` 校验战斗字段非负
/// （damage/range/armor_permille 拒载；cooldown_ticks 由 u64 类型保证非负、
/// TOML 负值解析即拒）；`armor_permille` 与武器载荷入 `ruleset_hash`。
#[test]
fn test_ruleset_combat_fields_validation_and_hash() {
    fn one_item(extra: &str) -> Result<Ruleset, RulesetError> {
        Ruleset::from_toml(&format!(
            r#"
build_radius = 8
max_queue_per_category = 100
production_rate_permille = 4000
[[items]]
id = 1
name = "x"
build_time = 1
footprint = [1, 1]
hp = 10
cost = 0
power = 0
category = "vehicle"
speed = 0
{extra}
"#
        ))
    }

    // 非负校验（拒载 = InvalidDef）。
    assert!(
        matches!(
            one_item("weapon = { damage = -1, range = 2, cooldown_ticks = 3 }"),
            Err(RulesetError::InvalidDef { .. })
        ),
        "damage 不得为负"
    );
    assert!(
        matches!(
            one_item("weapon = { damage = 1, range = -2, cooldown_ticks = 3 }"),
            Err(RulesetError::InvalidDef { .. })
        ),
        "range 不得为负"
    );
    assert!(
        matches!(one_item("armor_permille = -1"), Err(RulesetError::InvalidDef { .. })),
        "armor_permille 不得为负"
    );
    assert!(one_item("weapon = { damage = 1, range = 2, cooldown_ticks = -3 }").is_err(),
        "cooldown_ticks 为负 → u64 解析失败拒载");

    // 缺省护甲 = 1000‰（无减伤）。
    assert_eq!(one_item("").expect("缺省应可加载").items[&1].armor_permille, 1000);

    // armor_permille 入 ruleset_hash（差分）。
    let a = one_item("armor_permille = 750").unwrap();
    let b = one_item("armor_permille = 1000").unwrap();
    assert_ne!(a.hash(), b.hash(), "armor_permille 必须进 ruleset_hash");
    // 武器载荷入 ruleset_hash（damage 差分）。
    let c = one_item("weapon = { damage = 1, range = 2, cooldown_ticks = 3 }").unwrap();
    let d = one_item("weapon = { damage = 2, range = 2, cooldown_ticks = 3 }").unwrap();
    assert_ne!(c.hash(), d.hash(), "weapon.damage 必须进 ruleset_hash");
}

/// 规约（确定性回归）：同 seed 两跑、同指令序列 → 逐 tick 状态哈希全等
///（交战/追击/死亡清理不得引入任何非确定性）。
#[test]
fn test_combat_runs_deterministic_per_tick_hashes() {
    let mut runs = Vec::new();
    for _ in 0..2 {
        let mut e = engine(0xDEAD_BEEF_CAFE_F00D);
        let seat = Session::human_player(0);
        e.attach_session(seat.clone());
        let cmd = |seq, kind| PlayerCommand { player: 0, seq, tick: 0, kind };
        e.submit(&seat, cmd(1, CommandKind::Attack { units: vec![0, 2], target: 1 }))
            .expect("应入队");
        e.submit(&seat, cmd(2, CommandKind::Move { units: vec![2], to: GridPos { x: 7, y: 7 } }))
            .expect("应入队");
        e.submit(&seat, cmd(3, CommandKind::Attack { units: vec![2], target: 1 }))
            .expect("应入队");
        let mut hashes = Vec::new();
        for _ in 0..12 {
            e.step();
            hashes.push(e.state_hash());
        }
        runs.push(hashes);
    }
    assert_eq!(runs[0], runs[1], "同 seed 同指令必须逐 tick 哈希全等");
}

// ---- 真链路夹具（Engine 路径，同 movement.rs 口径）----

/// 8×8 开阔图：席位 0 两个 gunner（id 0/2）、席位 1 一个 sitting_duck（id 1）。
fn map() -> MapData {
    MapData {
        w: 8,
        h: 8,
        walk: vec![1; 64],
        build: vec![1; 64],
        ore: vec![0; 64],
        ore_regen_per_tick: 0,
        initial: vec![
            InitialEntity { owner: 0, item: GUNNER, at: GridPos { x: 0, y: 0 } },
            InitialEntity { owner: 1, item: DUCK, at: GridPos { x: 5, y: 0 } },
            InitialEntity { owner: 0, item: GUNNER, at: GridPos { x: 2, y: 7 } },
        ],
    }
}

fn engine(seed: u64) -> Engine {
    Engine::new(EngineConfig::default(), seed, map(), rules()).expect("构造引擎不应失败")
}

/// 观察面下发炮塔朝向：**有攻击目标就有 `turret`**，方向按目标相对位移取 8 档；
/// 没有目标 → `None`（客户端沿用上次朝向）。炮塔角度是观察期派生，不入状态哈希。
#[test]
fn test_observation_reports_turret_facing() {
    use protocol::facing8;
    use engine::{build_observation, Role, VisionState};

    let r = rules();
    // gunner 在 (0,0)，目标分别在东 / 南 / 西北三个方向（射程内）。
    for (tx, ty, expect) in [(3, 0, 0u8), (0, 3, 2), (-3, -3, 5)] {
        let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, tx, ty, 1_000)]);
        w.entities.get_mut(&1).unwrap().attack_target = Some(2);
        let obs = build_observation(&w, &r, 0, Role::Player, &VisionState::all_visible());
        let gunner = obs.entities.iter().find(|e| e.id == 1).expect("gunner 在观察面里");
        assert_eq!(gunner.attack_target, Some(2), "观察面下发攻击目标（开火特效追踪）");
        assert_eq!(
            gunner.turret,
            Some(expect),
            "目标在 ({tx},{ty}) 时炮塔应朝第 {expect} 档"
        );
        assert_eq!(
            gunner.turret,
            Some(facing8(i64::from(tx) * COORD_SCALE, i64::from(ty) * COORD_SCALE)),
            "口径必须与 facing8 一致"
        );

        // 目标丢失（无 attack_target）→ 不下发
        w.entities.get_mut(&1).unwrap().attack_target = None;
        let obs = build_observation(&w, &r, 0, Role::Player, &VisionState::all_visible());
        let gunner = obs.entities.iter().find(|e| e.id == 1).expect("gunner 在观察面里");
        assert_eq!(gunner.turret, None, "没有目标时不下发炮塔朝向");
    }
}

/// 观察面暴露攻击冷却：开火当 tick 重置为武器冷却（客户端据此画枪口焰/曳光弹）。
#[test]
fn test_observation_reports_attack_cooldown_after_fire() {
    use engine::{build_observation, Role, VisionState};
    let r = rules();
    // gunner(1) 在 (0,0)，duck(2) 在 (1,0) 射程内 → 自动索敌并开火（冷却 3）。
    let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, 1, 0, 1_000)]);
    tick_combat(&mut w, &r);
    let obs = build_observation(&w, &r, 0, Role::Player, &VisionState::all_visible());
    let gunner = obs.entities.iter().find(|e| e.id == 1).expect("gunner 在观察面里");
    assert_eq!(gunner.attack_target, Some(2), "自动索敌目标下发");
    assert_eq!(gunner.attack_cooldown, 3, "开火当 tick 冷却重置为 cooldown_ticks");
    // 下一 tick 未到冷却：递减为 2。
    tick_combat(&mut w, &r);
    let obs = build_observation(&w, &r, 0, Role::Player, &VisionState::all_visible());
    let gunner = obs.entities.iter().find(|e| e.id == 1).expect("gunner 在观察面里");
    assert_eq!(gunner.attack_cooldown, 2, "交战中冷却逐 tick 递减");
}

/// 被攻击的机动武装单位（速度 > 0）：即便攻击者在自身射程外，也会锁定攻击者并
/// 主动靠近反击；无武器/不可移动的守备单位不追。
#[test]
fn test_hit_mobile_unit_chases_out_of_range_attacker() {
    let r = rules();
    // 狙击塔(range 6) 在 (5,0) 射击枪手(range 2, speed 1024) 在 (0,0)：距离 5 在枪手射程外。
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, SNIPER_TOWER, 5, 0, 500),
    ]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].hp, 99, "枪手被狙击塔击中（1 伤害）");
    assert_eq!(
        w.entities[&1].attack_target,
        Some(2),
        "被射程外敌人攻击后应锁定攻击者准备反击"
    );
    assert!(!w.entities[&1].auto_attack, "反击追击按有序攻击处理（可移动靠近）");

    // 下一 tick 追击会设置 move_target 朝攻击者槽位靠近，最终进入射程开火。
    tick_combat(&mut w, &r);
    assert!(w.entities[&1].move_target.is_some(), "主动靠近攻击者");
    let start_x = w.entities[&1].pos_x;
    let r2 = r.clone();
    let map2 = map();
    let mut e = Engine::new_with_world(EngineConfig::default(), w, map2, r2).expect("应有可运行世界");
    let mut fired = false;
    for _ in 0..12 {
        e.step();
        if e.world().entities.get(&2).map(|t| t.hp < 500).unwrap_or(false) {
            fired = true;
            break;
        }
    }
    let u = &e.world().entities[&1];
    assert!(u.pos_x.0 > start_x.0, "枪手应向攻击者移动靠近");
    assert!(fired, "靠近进入射程后应反击开火");
}

/// 不可移动的短程炮台被射程外敌人攻击：不锁定、不追击（只有机动单位能靠近反击）。
#[test]
fn test_hit_immobile_turret_does_not_chase() {
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, SHORT_TURRET, 0, 0, 500),
        ent(2, 1, SNIPER_TOWER, 5, 0, 500),
    ]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].hp, 499, "短程炮台被击中");
    assert_eq!(w.entities[&1].attack_target, None, "不可移动炮台不追击射程外攻击者");
    assert_eq!(w.entities[&1].move_target, None);
}

/// 移动途中被射程外敌人攻击：不放弃原移动指令（不自动转向追击）。
#[test]
fn test_hit_moving_unit_keeps_move_order() {
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, SNIPER_TOWER, 5, 5, 500),
    ]);
    let order = GridPos { x: 0, y: 7 };
    w.entities.get_mut(&1).unwrap().move_target = Some(order.clone());
    tick_combat(&mut w, &r);
    let u = &w.entities[&1];
    assert_eq!(u.hp, 99, "移动中的枪手被射程外敌人击中");
    assert_eq!(u.attack_target, None, "移动中不转去追击射程外攻击者");
    assert_eq!(u.move_target, Some(order), "原移动指令必须保留");
}

/// 显式 Stop（原地待命）的机动单位被射程外敌人攻击：不自动追出去。
#[test]
fn test_hit_stopped_unit_does_not_chase() {
    use engine::OrderSummary;
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, SNIPER_TOWER, 5, 0, 500),
    ]);
    w.entities.get_mut(&1).unwrap().order = Some(OrderSummary::Stop);
    tick_combat(&mut w, &r);
    let u = &w.entities[&1];
    assert_eq!(u.attack_target, None, "Stop 指令优先，不自动追击");
    assert_eq!(u.move_target, None);
}

/// 显式 Attack 指令优先于自动反击：被射程外另一名敌人击中不换目标。
#[test]
fn test_hit_unit_with_explicit_attack_keeps_target() {
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, SNIPER_TOWER, 5, 0, 500),
        ent(3, 1, DUCK, 0, 1, 1000),
    ]);
    // 玩家已下令攻击 duck(3)。
    w.entities.get_mut(&1).unwrap().attack_target = Some(3);
    w.entities.get_mut(&1).unwrap().order =
        Some(engine::OrderSummary::Attack { target: 3 });
    tick_combat(&mut w, &r);
    let u = &w.entities[&1];
    assert_eq!(u.hp, 99, "被狙击塔击中");
    assert_eq!(u.attack_target, Some(3), "显式攻击指令目标保持，不被自动反击改指");
}

/// 玩家后续发出的 Attack 指令覆盖先前的自动反击目标（玩家/AI 接管玩家指令优先级最高）。
#[test]
fn test_player_attack_order_overrides_auto_retaliation() {
    use engine::OrderSummary;
    let r = rules();
    // 空闲枪手被狙击塔(2)从射程外击中 → 自动反击锁定 2；另有敌方 duck(3)。
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, SNIPER_TOWER, 5, 0, 500),
        ent(3, 1, DUCK, 0, 4, 1000),
    ]);
    tick_combat(&mut w, &r);
    assert_eq!(w.entities[&1].attack_target, Some(2), "先自动反击锁定攻击者");
    // 真人玩家席位发出显式 Attack duck(3) → 最高优先级，直接改指 3。
    let mut e = Engine::new_with_world(EngineConfig::default(), w, map(), r)
        .expect("预置世界应可开局");
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    e.submit(
        &seat,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Attack { units: vec![1], target: 3 },
        },
    )
    .expect("应入队");
    e.step();
    let u = &e.world().entities[&1];
    assert_eq!(u.attack_target, Some(3), "玩家 Attack 指令覆盖自动反击目标");
    assert_eq!(u.auto_attack, false);
    assert_eq!(u.order, Some(OrderSummary::Attack { target: 3 }));
}

// ---- 多席位：队友不自动索敌 / 攻击指令打队友无效 ----

use engine::{tick_combat_with_teams, TeamAssignment};

fn world3(entities: Vec<Entity>) -> WorldState {
    let mut w = world(entities);
    w.players.insert(2, PlayerState { funds: 1_000 });
    w
}

#[test]
fn test_ally_is_not_auto_acquired() {
    let r = rules();
    // 0 与 1 同队；敌人 2 在射程 2 内。若按 owner 判定会锁最近的队友 1。
    let mut w = world3(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, GUNNER, 1, 0, 100),
        ent(3, 2, DUCK, 2, 0, 1_000),
    ]);
    let teams = TeamAssignment::new(vec![0, 0, 1]).expect("队伍映射");
    tick_combat_with_teams(&mut w, &r, &teams);
    assert_eq!(
        w.entities[&1].attack_target,
        Some(3),
        "必须锁敌人 3，而不是同队的 2"
    );
}

#[test]
fn test_enemy_is_still_acquired_in_team_game() {
    let r = rules();
    let mut w = world3(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, DUCK, 2, 0, 1_000),
        ent(3, 2, GUNNER, 7, 7, 100),
    ]);
    let teams = TeamAssignment::new(vec![0, 1, 1]).expect("队伍映射");
    tick_combat_with_teams(&mut w, &r, &teams);
    assert_eq!(w.entities[&1].attack_target, Some(2), "敌人仍必须被索敌");
}

#[test]
fn test_attack_order_on_ally_ignored() {
    let mut e = Engine::new_with_world_and_teams(
        EngineConfig::default(),
        world3(vec![
            ent(1, 0, GUNNER, 0, 0, 100),
            ent(2, 1, GUNNER, 1, 0, 100),
            ent(3, 2, DUCK, 7, 7, 1_000),
        ]),
        map(),
        rules(),
        TeamAssignment::new(vec![0, 0, 1]).expect("队伍映射"),
    )
    .expect("预置世界应可开局");
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    e.submit(
        &seat,
        PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Attack { units: vec![1], target: 2 },
        },
    )
    .expect("指令应入队");
    e.step();
    assert_eq!(
        e.world().entities[&1].attack_target,
        None,
        "打队友的 Attack 必须静默无效（目标在射程外，不会被自动索敌重新锁定）"
    );
}

// ===========================================================================
// E9（审查 D5）：实体移除收敛到 lifecycle::remove_entity
// ===========================================================================

#[test]
fn test_remove_entity_clears_attack_references() {
    use engine::remove_entity;
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, GUNNER, 0, 0, 100),
        ent(2, 1, DUCK, 5, 0, 500),
        ent(3, 0, GUNNER, 1, 0, 100),
    ]);
    for id in [1u64, 3] {
        let e = w.entities.get_mut(&id).unwrap();
        e.attack_target = Some(2);
        e.move_target = Some(GridPos { x: 4, y: 0 });
        e.move_int.path_param = 5;
    }
    remove_entity(&mut w, &r, 2);
    assert!(!w.entities.contains_key(&2), "目标从实体表移除");
    for id in [1u64, 3] {
        let e = &w.entities[&id];
        assert_eq!(e.attack_target, None, "攻击引用清理（实体 {id}）");
        assert_eq!(e.move_target, None, "显式追击 move_target 清理（实体 {id}）");
        assert_eq!(e.move_int.path_param, 0, "路径进度清理（实体 {id}）");
    }
}

#[test]
fn test_remove_entity_keeps_move_for_auto_attackers() {
    use engine::remove_entity;
    let r = rules();
    let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, 2, 0, 500)]);
    {
        let e = w.entities.get_mut(&1).unwrap();
        e.move_target = Some(GridPos { x: 7, y: 0 });
        e.move_int.path_param = 3;
        e.attack_target = Some(2);
        e.auto_attack = true;
    }
    remove_entity(&mut w, &r, 2);
    let u = &w.entities[&1];
    assert_eq!(u.attack_target, None);
    assert!(!u.auto_attack);
    assert_eq!(u.move_target, Some(GridPos { x: 7, y: 0 }), "移动中自动目标保留移动指令");
    assert_eq!(u.move_int.path_param, 3, "保留路径进度");
}

#[test]
fn test_remove_entity_runs_production_hook() {
    use engine::remove_entity;
    let r = rules();
    let mut w = world(vec![ent(1, 0, BARRACKS, 0, 0, 800)]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("兵营在场可入队");
    let power = settle_power(&mut w, &r);
    for _ in 0..5 {
        tick_production(&mut w, &r, &power);
    }
    let paid = w.queues[&(0, ItemCategory::Infantry)][0].paid;
    assert_eq!(paid, 20);
    let funds_before = w.players[&0].funds;
    remove_entity(&mut w, &r, 1);
    assert!(!w.entities.contains_key(&1));
    assert!(!w.queues.contains_key(&(0, ItemCategory::Infantry)), "队列取消");
    assert_eq!(w.players[&0].funds, funds_before + paid, "退已付");
}

#[test]
fn test_remove_entity_clears_miner_refinery_reference() {
    use engine::{remove_entity, MinerPhase, MinerState};
    let r = rules();
    let mut w = world(vec![ent(1, 0, GUNNER, 0, 0, 100), ent(2, 1, DUCK, 5, 0, 500)]);
    w.entities.insert(
        3,
        Entity {
            id: 3,
            owner: 0,
            kind: 4,
            pos_x: Fixed(COORD_SCALE),
            pos_y: Fixed(0),
            hp: 100,
            move_int: MoveIntegrator { path_param: 7, remainder: Fixed(0) },
            order: None,
            move_target: Some(GridPos { x: 5, y: 0 }),
            attack_target: None,
            attack_cooldown: 0,
            auto_attack: false,
            repairing: false,
            deploy: None,
            miner: Some(MinerState {
                override_active: false,
                load: 120,
                target_ore: Some((3, 3)),
                target_refinery: Some(2),
                phase: MinerPhase::TravelingToRefinery,
                stuck_ticks: 0,
            }),
        },
    );
    remove_entity(&mut w, &r, 2);
    let u = &w.entities[&3];
    let st = u.miner.unwrap();
    assert_eq!(st.target_refinery, None, "矿车精炼厂引用清理");
    assert_eq!(st.phase, MinerPhase::Idle, "返程中目标消失回 Idle");
    assert_eq!(st.load, 120, "载量保留");
    assert_eq!(st.target_ore, Some((3, 3)));
    assert_eq!(u.move_target, None, "旧 leg 停止");
    assert_eq!(u.move_int.path_param, 0);
}

/// 击毁 / 出售 / 席位淘汰三条移除路径：除资金（出售返还）外，世界完全一致。
#[test]
fn test_apply_damage_and_sell_and_destroy_seat_agree() {
    use engine::{apply_sell, QueueEntry};
    use engine::verdict::destroy_seat;
    use std::collections::VecDeque;
    let r = rules();
    let make = || {
        let mut w = world(vec![
            ent(1, 1, BARRACKS, 4, 0, 800),
            ent(2, 0, GUNNER, 0, 0, 100),
            ent(3, 0, GUNNER, 1, 2, 100),
        ]);
        for id in [2u64, 3] {
            let e = w.entities.get_mut(&id).unwrap();
            e.attack_target = Some(1);
            e.move_target = Some(GridPos { x: 5, y: 0 });
            e.move_int.path_param = 3;
        }
        w.entities.get_mut(&3).unwrap().auto_attack = true;
        w.queues.insert(
            (1, ItemCategory::Infantry),
            VecDeque::from([QueueEntry { item: INFANTRY, progress: 20_000, total: 200_000, paid: 20 }]),
        );
        w
    };
    let mut w_dmg = make();
    let mut w_sell = make();
    let mut w_destroy = make();
    assert!(engine::apply_damage(&mut w_dmg, &r, 1, i64::MAX));
    apply_sell(&mut w_sell, &r, 1, 1).expect("可出售");
    destroy_seat(&mut w_destroy, &r, 1);

    assert_eq!(w_dmg.entities, w_sell.entities, "击毁 vs 出售：实体表一致");
    assert_eq!(w_dmg.entities, w_destroy.entities, "击毁 vs 淘汰：实体表一致");
    assert_eq!(w_dmg.queues, w_sell.queues, "队列清理一致");
    assert_eq!(w_dmg.queues, w_destroy.queues, "队列清理一致");
    assert_eq!(w_dmg.primary_producer, w_destroy.primary_producer);
    // 资金：击毁/淘汰都只退队列已付 20；出售多退 50%（满血兵营 250）。
    let base = 1_000;
    assert_eq!(w_dmg.players[&1].funds, base + 20);
    assert_eq!(w_destroy.players[&1].funds, base + 20);
    assert_eq!(w_sell.players[&1].funds, base + 20 + 250);
}

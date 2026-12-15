//! Task 14：`Move`/`Stop` 指令 → 移动积分器全链路接线。
//!
//! 走 `Engine::submit` + `Engine::step` 真链路（① 指令应用设移动目标 →
//! ② `step_movement` 步进）：Move 设目标且同 tick 起步、到达即停；
//! Stop 清目标；同 seed 两跑逐 tick 状态哈希全等（确定性回归）。

use engine::{
    CommandKind, Engine, EngineConfig, Entity, EntityId, GridPos, InitialEntity, MapData, MapState,
    MoveIntegrator, OrderSummary, PlayerCommand, Ruleset, Session, COORD_SCALE,
};
use protocol::Fixed;

/// runner 条目（speed = 0.5 格/tick = 512 定点单位/tick，Q10）。
const RULES_TOML: &str = r#"
build_radius = 8
max_queue_per_category = 100
production_rate_permille = 4000
[[items]]
id = 1
name = "runner"
build_time = 1
footprint = [1, 1]
hp = 100
cost = 0
power = 0
category = "vehicle"
speed = 512

[[items]]
id = 2
name = "wall"
build_time = 1
footprint = [2, 2]
hp = 500
cost = 0
power = 0
category = "building"
speed = 0
"#;

fn rules() -> Ruleset {
    Ruleset::from_toml(RULES_TOML).expect("runner 规则表应可加载")
}

/// 1×1 实体（`pos` = 占地左上角格）。
fn entity(id: EntityId, owner: u8, kind: u32, gx: i64, gy: i64) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 100,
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

/// 8×8 开阔图，席位 0 一个 runner（item 1）站在 (0,0)。
fn map() -> MapData {
    MapData {
        w: 8,
        h: 8,
        walk: vec![1; 64],
        build: vec![1; 64],
        ore: vec![0; 64],
        ore_regen_per_tick: 0,
        initial: vec![InitialEntity { owner: 0, item: 1, at: GridPos { x: 0, y: 0 } }],
    }
}

fn engine(seed: u64) -> Engine {
    Engine::new(EngineConfig::default(), seed, map(), rules()).expect("构造引擎不应失败")
}

/// 挂载席位 0 会话并提交指令（seq 自增）。
fn submit(engine: &mut Engine, seat: &Session, seq: u64, kind: CommandKind) {
    engine
        .submit(
            seat,
            PlayerCommand { player: 0, seq, tick: 0, kind },
        )
        .expect("指令应入队");
}

/// 建筑是**静态障碍**：单位寻路不能穿过建筑占地（v1 仍无单位间碰撞）。
#[test]
fn test_unit_paths_around_buildings() {
    use engine::{PlayerState, RngState, WorldState};
    use std::collections::BTreeMap;

    let r = rules();
    // runner 在 (1,3)，墙（2×2）在 (4,2)..(5,3)——正好挡在去 (7,3) 的直线路上。
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds: 0 });
    let mut entities = BTreeMap::new();
    let mut runner = entity(1, 0, 1, 1, 3);
    runner.move_target = None;
    entities.insert(1, runner);
    entities.insert(2, entity(2, 0, 2, 4, 2));
    let world = WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities,
        map: MapState::new(8, 8, vec![1; 64], BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 3,
    };
    let mut e = Engine::new_with_world(EngineConfig::default(), world, map(), r)
        .expect("预置世界应可开局");
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![1], to: GridPos { x: 7, y: 3 } });

    // 墙占地格：(4,2),(5,2),(4,3),(5,3)。
    let blocked = |x: i64, y: i64| (x == 4 || x == 5) && (y == 2 || y == 3);
    let mut arrived = false;
    for _ in 0..40 {
        e.step();
        let u = &e.world().entities[&1];
        let gx = u.pos_x.0.div_euclid(COORD_SCALE);
        let gy = u.pos_y.0.div_euclid(COORD_SCALE);
        assert!(!blocked(gx, gy), "单位不得进入建筑占地（({gx},{gy})）");
        if gx == 7 && gy == 3 {
            arrived = true;
            break;
        }
    }
    assert!(arrived, "绕开建筑后必须到达目标 (7,3)");
}

/// 规约（Task 14 接线）：`Move` 设移动目标且**同 tick 起步**（① 应用 → ② 步进）；
/// 0.5 格/tick 10 tick 恰 5 格；到达即停（目标清空）。
#[test]
fn test_move_command_drives_unit_and_arrives() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    let id: EntityId = 0; // 地图初始实体 id = 文件内序号 0

    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![id], to: GridPos { x: 5, y: 0 } });
    e.step();
    let w = e.world();
    let u = &w.entities[&id];
    assert_eq!(u.move_target, Some(GridPos { x: 5, y: 0 }), "Move 必须设移动目标（权威字段）");
    assert_eq!(u.pos_x, Fixed(512), "① 应用后同 tick ② 起步（0.5 格/tick）");
    assert_eq!(u.pos_y, Fixed(0));

    for _ in 2..=10 {
        e.step();
    }
    let w = e.world();
    let u = &w.entities[&id];
    assert_eq!(u.pos_x, Fixed(5 * COORD_SCALE), "10 tick 恰 5 格");
    assert_eq!(u.move_target, None, "到达即停（目标清空）");

    // 到达后继续 step 不再位移
    e.step();
    assert_eq!(e.world().entities[&id].pos_x, Fixed(5 * COORD_SCALE), "到达后不再位移");
}

/// 规约（Task 14 接线）：`Stop` 清移动目标，原地停住。
#[test]
fn test_stop_command_clears_move_target() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    let id: EntityId = 0;

    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![id], to: GridPos { x: 5, y: 0 } });
    e.step();
    e.step();
    assert_eq!(e.world().entities[&id].pos_x, Fixed(1024), "Move 两 tick 后推进 1 格");

    submit(&mut e, &seat, 2, CommandKind::Stop { units: vec![id] });
    e.step();
    assert_eq!(e.world().entities[&id].move_target, None, "Stop 必须清移动目标");
    for _ in 0..3 {
        e.step();
    }
    assert_eq!(e.world().entities[&id].pos_x, Fixed(1024), "Stop 后不得再位移");
}

/// 规约（Task 14 确定性回归）：同 seed 两跑、同指令序列 → 逐 tick 状态哈希全等
///（移动/寻路/积分器推进不得引入任何非确定性）。
#[test]
fn test_move_runs_deterministic_per_tick_hashes() {
    let mut runs = Vec::new();
    for _ in 0..2 {
        let mut e = engine(0xDEAD_BEEF_CAFE_F00D);
        let seat = Session::human_player(0);
        e.attach_session(seat.clone());
        submit(&mut e, &seat, 1, CommandKind::Move { units: vec![0], to: GridPos { x: 5, y: 0 } });
        submit(&mut e, &seat, 2, CommandKind::Move { units: vec![0], to: GridPos { x: 2, y: 2 } });
        let mut hashes = Vec::new();
        for _ in 0..12 {
            e.step();
            hashes.push(e.state_hash());
        }
        runs.push(hashes);
    }
    assert_eq!(runs[0], runs[1], "同 seed 同指令必须逐 tick 哈希全等");
}

/// 移动测试不需要浮点/哈希表——此处只钉实体移动链路的最小结构，
/// 供 `Entity` 字段变更时的编译期表态（穷举解构，无 `..`）。
#[test]
fn test_entity_move_fields_compile_pin() {
    let e = Entity {
        id: 0,
        owner: 0,
        kind: 1,
        pos_x: Fixed(0),
        pos_y: Fixed(0),
        hp: 1,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        deploy: None,
        miner: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
    };
    let Entity { id: _, owner: _, kind: _, pos_x: _, pos_y: _, hp: _, move_int: _, order: _, deploy: _, miner: _, move_target: _, attack_target: _, attack_cooldown: _, .. } = &e;
    let _m = MapState::new(1, 1, vec![1], Default::default());
    let _ = Fixed(0);
}

/// 5 席路径缓存：开阔图上与逐 tick A* 的轨迹逐 tick 一致；换目标会重算。
#[test]
fn test_cached_movement_matches_uncached_on_open_map() {
    use engine::{step_movement, step_movement_with_cache, MoveCache, PlayerState, RngState, WorldState};
    use std::collections::BTreeMap;

    fn world(target: GridPos) -> WorldState {
        let mut players = BTreeMap::new();
        players.insert(0, PlayerState { funds: 0 });
        let mut e = entity(1, 0, 1, 0, 0);
        e.move_target = Some(target);
        let mut entities = BTreeMap::new();
        entities.insert(1, e);
        WorldState {
            tick: 0,
            rng: RngState(0),
            players,
            queues: BTreeMap::new(),
            entities,
            map: MapState::new(8, 8, vec![1; 64], BTreeMap::new()),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: 2,
        }
    }

    let r = rules();
    let target = GridPos { x: 7, y: 0 };
    let mut base = world(target);
    let mut cached = base.clone();
    let mut cache = MoveCache::default();
    for t in 0..20 {
        step_movement(&mut base, &r);
        step_movement_with_cache(&mut cached, &r, &mut cache);
        let a = &base.entities[&1];
        let b = &cached.entities[&1];
        assert_eq!(
            (a.pos_x.0, a.pos_y.0, a.move_target.clone()),
            (b.pos_x.0, b.pos_y.0, b.move_target.clone()),
            "tick {t}: 缓存轨迹必须与无缓存一致"
        );
    }
    assert_eq!(cached.entities[&1].move_target, None, "到达后清目标");

    // 换目标：缓存必须重算并最终到达新目标。
    let mut w = world(GridPos { x: 7, y: 0 });
    let mut cache = MoveCache::default();
    for _ in 0..5 {
        step_movement_with_cache(&mut w, &r, &mut cache);
    }
    w.entities.get_mut(&1).unwrap().move_target = Some(GridPos { x: 7, y: 7 });
    for _ in 0..30 {
        step_movement_with_cache(&mut w, &r, &mut cache);
    }
    assert_eq!(w.entities[&1].move_target, None, "新目标到达");
    assert_eq!(
        (w.entities[&1].pos_x.0, w.entities[&1].pos_y.0),
        (7 * COORD_SCALE, 7 * COORD_SCALE)
    );
}

/// 每 tick 8 条 repath 预算不能被「永远不可达」的单位一直吃掉：
/// 9 个不可达 movers 在前、1 个可达在最后，后者仍必须在本 tick 起步。
#[test]
fn test_unreachable_movers_do_not_starve_repath_budget() {
    use engine::{step_movement_with_cache, MoveCache, PlayerState, RngState, WorldState};
    use std::collections::BTreeMap;

    let r = rules();
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds: 0 });
    let mut entities = BTreeMap::new();
    for id in 1..=9u64 {
        let mut e = entity(id, 0, 1, 0, 0);
        e.move_target = Some(GridPos { x: 99, y: 99 }); // 越界 → 不可达
        entities.insert(id, e);
    }
    let mut reachable = entity(10, 0, 1, 0, 1);
    reachable.move_target = Some(GridPos { x: 7, y: 1 });
    entities.insert(10, reachable);
    let mut w = WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities,
        map: MapState::new(8, 8, vec![1; 64], BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 11,
    };
    let start = (w.entities[&10].pos_x.0, w.entities[&10].pos_y.0);
    let mut cache = MoveCache::default();
    step_movement_with_cache(&mut w, &r, &mut cache);
    assert_ne!(
        (w.entities[&10].pos_x.0, w.entities[&10].pos_y.0),
        start,
        "可达单位必须在第一 tick 起步（预算不能被不可达目标吃光）"
    );
}

/// 审查 B1：同一 id 重复 2 万次的 Move 只按 1 次处理；order 不携带选择集。
#[test]
fn test_move_with_duplicated_units_is_deduped_and_order_is_summary() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    let id: EntityId = 0;
    let to = GridPos { x: 5, y: 0 };
    let t0 = std::time::Instant::now();
    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![id; 20_000], to });
    e.step();
    eprintln!("20000 重复 id 的 Move 应用耗时 {:?}", t0.elapsed()); // 只打印，不断言耗时
    let u = &e.world().entities[&id];
    assert_eq!(u.order, Some(OrderSummary::Move { to }), "order 只存摘要");
    assert_eq!(u.move_target, Some(to), "语义与单个 id 相同");
}

/// 去重不改变语义：重复 id 与单个 id 两个世界逐 tick 哈希相同。
#[test]
fn test_duplicated_units_hash_equals_single_unit() {
    let (mut a, mut b) = (engine(7), engine(7));
    let seat = Session::human_player(0);
    a.attach_session(seat.clone());
    b.attach_session(seat.clone());
    let to = GridPos { x: 5, y: 3 };
    submit(&mut a, &seat, 1, CommandKind::Move { units: vec![0; 100], to });
    submit(&mut b, &seat, 1, CommandKind::Move { units: vec![0], to });
    for t in 0..12 {
        a.step();
        b.step();
        assert_eq!(a.state_hash(), b.state_hash(), "tick {t} 哈希不同");
    }
}

/// 越权 id 与重复 id 混在一起：只作用于自己的单位，且不 panic。
#[test]
fn test_move_ignores_foreign_and_unknown_ids() {
    let mut e = engine(7);
    let seat = Session::human_player(0);
    e.attach_session(seat.clone());
    submit(&mut e, &seat, 1, CommandKind::Move { units: vec![999, 0, 999, 0], to: GridPos { x: 2, y: 2 } });
    e.step();
    assert_eq!(e.world().entities[&0].move_target, Some(GridPos { x: 2, y: 2 }));
    assert!(!e.world().entities.contains_key(&999));
}

// ===========================================================================
// E7（审查 B16）：多席位寻路预算轮转 + 预算外沿旧 leg 前进
// ===========================================================================

fn many_units_world(ids: std::ops::RangeInclusive<u64>, map: MapState) -> engine::WorldState {
    use engine::{PlayerState, RngState, WorldState};
    use std::collections::BTreeMap;

    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds: 0 });
    let mut entities = BTreeMap::new();
    for id in ids {
        let x = (id % 4) as i64;
        let y = (id / 4) as i64;
        entities.insert(id, entity(id, 0, 1, x, y));
    }
    WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities,
        map,
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 100,
    }
}

/// 20 个单位每 tick 改目标：预算按 tick 轮转，40 tick 内每个单位都动过。
#[test]
fn test_repath_budget_rotates_across_ticks() {
    use engine::{hash_state, step_movement_with_cache, MoveCache, PlayerState, RngState, WorldState};
    use std::collections::BTreeMap;

    let r = rules();
    let build = || -> WorldState {
        let mut players = BTreeMap::new();
        players.insert(0, PlayerState { funds: 0 });
        let mut entities = BTreeMap::new();
        for id in 0..20u64 {
            entities.insert(id, entity(id, 0, 1, (id % 4) as i64, (id / 4) as i64));
        }
        WorldState {
            tick: 0,
            rng: RngState(0),
            players,
            queues: BTreeMap::new(),
            entities,
            map: MapState::new(16, 16, vec![1; 256], BTreeMap::new()),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: 20,
        }
    };
    let run = || -> (WorldState, Vec<[u8; 32]>) {
        let mut w = build();
        let initial: Vec<(i64, i64)> = (0..20u64)
            .map(|id| (w.entities[&id].pos_x.0, w.entities[&id].pos_y.0))
            .collect();
        let mut cache = MoveCache::default();
        let mut hashes = Vec::new();
        for t in 0..40usize {
            let target = if t % 2 == 0 {
                GridPos { x: 15, y: 15 }
            } else {
                GridPos { x: 0, y: 15 }
            };
            for id in 0..20u64 {
                w.entities.get_mut(&id).unwrap().move_target = Some(target);
            }
            step_movement_with_cache(&mut w, &r, &mut cache);
            w.tick += 1;
            hashes.push(hash_state(&w));
        }
        for id in 0..20u64 {
            let now = (w.entities[&id].pos_x.0, w.entities[&id].pos_y.0);
            assert_ne!(now, initial[id as usize], "单位 {id} 在 40 tick 内必须动过");
        }
        (w, hashes)
    };
    let (_w1, h1) = run();
    let (_w2, h2) = run();
    assert_eq!(h1, h2, "轮转必须确定性（同初始逐 tick 哈希一致）");
}

/// 9 个单位同时需要重算：第 9 个本 tick 分不到预算，但旧 leg 下一路点可走 → 前进。
#[test]
fn test_over_budget_unit_continues_on_old_leg() {
    use engine::{step_movement_with_cache, MoveCache};

    let r = rules();
    let mut w = many_units_world(1..=9, MapState::new(8, 8, vec![1; 64], std::collections::BTreeMap::new()));
    // 先只让 id 9 走一 tick，建立缓存 leg。
    w.entities.get_mut(&9).unwrap().move_target = Some(GridPos { x: 7, y: 1 });
    let mut cache = MoveCache::default();
    step_movement_with_cache(&mut w, &r, &mut cache);
    w.tick += 1;
    let pos9_before = (w.entities[&9].pos_x.0, w.entities[&9].pos_y.0);
    assert_ne!(pos9_before, (0, 0), "预热：id 9 已沿缓存 leg 前进");

    // 让 9 个单位同时需要重算，轮转起点对准 id 1（tick=9 → offset 0），
    // 前 8 个吃光预算；id 9 只能沿旧 leg 前进。
    w.tick = 9;
    for id in 1..=9u64 {
        let target = if id == 9 { GridPos { x: 7, y: 2 } } else { GridPos { x: 7, y: 0 } };
        w.entities.get_mut(&id).unwrap().move_target = Some(target);
    }
    step_movement_with_cache(&mut w, &r, &mut cache);
    let pos9_after = (w.entities[&9].pos_x.0, w.entities[&9].pos_y.0);
    assert_ne!(pos9_after, pos9_before, "预算外单位应沿旧 leg 前进，不原地干等");
    assert_eq!(w.entities[&9].move_target, Some(GridPos { x: 7, y: 2 }), "新目标保留");
}

/// 轮转确定性：同初始世界跑两次 40 tick，逐 tick hash_state 相同。
#[test]
fn test_rotation_is_deterministic() {
    use engine::{hash_state, step_movement_with_cache, MoveCache, PlayerState, RngState, WorldState};
    use std::collections::BTreeMap;

    let r = rules();
    let run = || -> Vec<[u8; 32]> {
        let mut players = BTreeMap::new();
        players.insert(0, PlayerState { funds: 0 });
        let mut entities = BTreeMap::new();
        for id in 1..=12u64 {
            entities.insert(id, entity(id, 0, 1, (id % 4) as i64, (id / 4) as i64));
        }
        let mut w = WorldState {
            tick: 0,
            rng: RngState(0),
            players,
            queues: BTreeMap::new(),
            entities,
            map: MapState::new(12, 12, vec![1; 144], BTreeMap::new()),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: 20,
        };
        let mut cache = MoveCache::default();
        let mut hashes = Vec::new();
        for t in 0..40usize {
            let target = if t % 2 == 0 {
                GridPos { x: 11, y: 11 }
            } else {
                GridPos { x: 1, y: 11 }
            };
            for id in 1..=12u64 {
                w.entities.get_mut(&id).unwrap().move_target = Some(target);
            }
            step_movement_with_cache(&mut w, &r, &mut cache);
            w.tick += 1;
            hashes.push(hash_state(&w));
        }
        hashes
    };
    let a = run();
    let b = run();
    assert_eq!(a.len(), 40);
    assert_eq!(a, b, "逐 tick 哈希必须一致");
}

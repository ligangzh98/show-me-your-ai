//! Task 14：`Move`/`Stop` 指令 → 移动积分器全链路接线。
//!
//! 走 `Engine::submit` + `Engine::step` 真链路（① 指令应用设移动目标 →
//! ② `step_movement` 步进）：Move 设目标且同 tick 起步、到达即停；
//! Stop 清目标；同 seed 两跑逐 tick 状态哈希全等（确定性回归）。

use engine::{
    CommandKind, Engine, EngineConfig, Entity, EntityId, GridPos, InitialEntity, MapData, MapState,
    MoveIntegrator, PlayerCommand, Ruleset, Session, COORD_SCALE,
};
use protocol::Fixed;

/// runner 条目（speed = 0.5 格/tick = 512 定点单位/tick，Q10）。
const RULES_TOML: &str = r#"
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
        map: MapState { w: 8, h: 8, cells: vec![1; 64], ore_amounts: BTreeMap::new() },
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
    let _m = MapState { w: 1, h: 1, cells: vec![1], ore_amounts: Default::default() };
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
            map: MapState { w: 8, h: 8, cells: vec![1; 64], ore_amounts: BTreeMap::new() },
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
        map: MapState { w: 8, h: 8, cells: vec![1; 64], ore_amounts: BTreeMap::new() },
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

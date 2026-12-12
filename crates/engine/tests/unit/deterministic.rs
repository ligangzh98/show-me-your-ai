//! M0-UNIT 1/5：定点 trunc 舍入奇对称 + 溢出饱和（规约 `deterministic.rs`）。
//!
//! 后续任务（移动积分器、状态哈希覆盖）在此文件追加测试。

use protocol::{take_overflow_event, Fixed};

#[test]
fn test_trunc_symmetric() {
    let _ = take_overflow_event(); // 清残留，保证断言起点干净

    // trunc(-3/2) == -trunc(3/2) == ±1（语义整数口径：from_int → 运算 → to_int）
    let neg = Fixed::from_int(-3).div_trunc(Fixed::from_int(2)).to_int();
    let pos = Fixed::from_int(3).div_trunc(Fixed::from_int(2)).to_int();
    assert_eq!(neg, -1, "trunc(-3/2) 应为 -1");
    assert_eq!(pos, 1, "trunc(3/2) 应为 1");
    assert_eq!(neg, -pos, "trunc 必须奇对称 trunc(-x) = -trunc(x)");

    // div_trunc 自身向零截断：非精确除法同样奇对称（-3072/7 = -438.857… → -438）
    assert_eq!(Fixed(-3).div_trunc(Fixed(7)), Fixed(-438));
    assert_eq!(Fixed(3).div_trunc(Fixed(7)), Fixed(438));

    // 亚单位乘积截断为 0（「小速度吞零」的来源；负向同规）
    assert_eq!(Fixed(1).mul_trunc(Fixed(1)), Fixed(0));
    assert_eq!(Fixed(-1).mul_trunc(Fixed(1)), Fixed(0));

    // mul_pct_trunc 同规：750‰ 作用于 3 → 2、-3 → -2，奇对称
    let mn = Fixed::from_int(-3).mul_pct_trunc(750).to_int();
    let mp = Fixed::from_int(3).mul_pct_trunc(750).to_int();
    assert_eq!(mn, -2, "mul_pct_trunc(-3, 750‰) 应为 -2");
    assert_eq!(mp, 2, "mul_pct_trunc(3, 750‰) 应为 2");
    assert_eq!(mn, -mp, "mul_pct_trunc 必须奇对称");

    assert!(!take_overflow_event(), "正常运算不应触发溢出事件");
}

#[test]
fn test_overflow_saturating_no_wraparound() {
    let _ = take_overflow_event();

    // 加法：i64::MAX + 1 == i64::MAX（饱和，不回绕）；debug 断言位（溢出事件）被触发
    let r = Fixed(i64::MAX).add_sat(Fixed(1));
    assert_eq!(r.0, i64::MAX, "上溢必须饱和到 i64::MAX，禁止 wrap");
    assert!(take_overflow_event(), "饱和必须置溢出事件（debug 断言位）");
    assert!(!take_overflow_event(), "take 必须读取并清除");

    // 减法下溢：i64::MIN - 1 == i64::MIN（下溢不翻成巨值）
    assert_eq!(Fixed(i64::MIN).sub_sat(Fixed(1)).0, i64::MIN);
    assert!(take_overflow_event());

    // 乘法：i128 中间值 → 向零截断 → 饱和回 i64
    assert_eq!(Fixed(i64::MAX).mul_trunc(Fixed(i64::MAX)).0, i64::MAX);
    assert!(take_overflow_event());

    // 除法：a * COORD_SCALE / b 超出 i64 范围 → 饱和
    assert_eq!(Fixed(i64::MAX).div_trunc(Fixed(1)).0, i64::MAX);
    assert!(take_overflow_event());

    // 千分比乘法超界 → 饱和
    assert_eq!(Fixed(i64::MAX).mul_pct_trunc(i64::MAX).0, i64::MAX);
    assert!(take_overflow_event());

    // 无溢出的运算不置位
    assert_eq!(Fixed(1).add_sat(Fixed(1)).0, 2);
    assert!(!take_overflow_event());
}

#[test]
fn test_div_by_zero_flags_not_panics() {
    let _ = take_overflow_event();
    // 除零不 panic：确定性返回 0 并置同一事件旗标（tick 边界断言可捕获）
    assert_eq!(Fixed(123).div_trunc(Fixed(0)), Fixed(0));
    assert!(take_overflow_event());
}

// ===========================================================================
// M0-UNIT 3/4/6：WorldState 权威字段哈希覆盖（Task 3）
// ===========================================================================

use std::collections::{BTreeMap, VecDeque};

use engine::{
    hash_state, DeployState, Entity, ItemCategory, MapState, MinerPhase, MinerState, MoveIntegrator,
    PlayerState, QueueEntry, RngState, WorldState,
};
use protocol::{CommandKind, GridPos};

/// 基准世界：两个玩家、两个实体（**故意乱序插入**）、一张小图。
/// 所有权威字段都有代表值；负定点数用于覆盖两补码符号位。
fn entity_alpha() -> Entity {
    Entity {
        id: 7,
        owner: 1,
        kind: 3,
        pos_x: Fixed(2048),
        pos_y: Fixed(-1024),
        hp: 25_600,
        move_int: MoveIntegrator { path_param: 11, remainder: Fixed(-7) },
        order: Some(CommandKind::Move { units: vec![7, 3], to: GridPos { x: 2, y: 3 } }),
        deploy: Some(DeployState::BuildingComplete { from_item: 2 }),
        // 矿车态代表值（Task 10）：override/载量/目标格/阶段全字段占位。
        miner: Some(MinerState {
            override_active: true,
            load: 3,
            target_ore: Some((2, 3)),
            phase: MinerPhase::TravelingToOre { ticks_left: 4 },
        }),
    }
}

fn entity_beta() -> Entity {
    Entity {
        id: 3,
        owner: 0,
        kind: 1,
        pos_x: Fixed(0),
        pos_y: Fixed(512),
        hp: 12_800,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        deploy: Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 1 }),
        miner: None,
    }
}

fn baseline() -> WorldState {
    // 乱序插入：哈希必须与插入顺序无关（BTreeMap 自然键序 + 规范化编码）
    let mut players = BTreeMap::new();
    players.insert(1, PlayerState { funds: 4_000 });
    players.insert(0, PlayerState { funds: 5_000 });
    // 生产队列代表值（Task 12 + 预审修正：键 = 席位 × 类别）：席位 0 建筑队列
    // 两条占位（FIFO 序本身是权威状态）、席位 1 步兵队列一条。
    let mut queues = BTreeMap::new();
    queues.insert(
        (1, ItemCategory::Infantry),
        VecDeque::from([QueueEntry { item: 6, progress: 12, total: 34 }]),
    );
    queues.insert(
        (0, ItemCategory::Building),
        VecDeque::from([
            QueueEntry { item: 4, progress: 300, total: 900 },
            QueueEntry { item: 5, progress: 0, total: 1 },
        ]),
    );
    let mut entities = BTreeMap::new();
    entities.insert(7, entity_alpha());
    entities.insert(3, entity_beta());
    WorldState {
        tick: 42,
        rng: RngState(0xDEAD_BEEF_CAFE_F00D),
        players,
        queues,
        entities,
        map: MapState {
            cells: vec![0, 1, 2, 255, 7],
            // 矿脉储量代表值：负坐标覆盖符号位。
            ore_amounts: BTreeMap::from([((-3, 7), 12_345u32), ((4, 5), 1)]),
        },
        // 完成未放置建筑（Task 12）：完成序即写入序（Vec 序是权威状态）。
        pending_placement: vec![(0, 3), (1, 4)],
        next_entity_id: 9,
    }
}

/// 规约 M0-UNIT 3：每个权威字段扰动一次 → 哈希必变；同状态必同哈希。
#[test]
fn test_hash_changes_on_any_authoritative_field() {
    let base = baseline();
    let h0 = hash_state(&base);

    // 同状态重构必同哈希（规范化序列化：同状态必同字节）
    assert_eq!(h0, hash_state(&baseline()), "同状态必须同哈希");
    // 插入顺序无关：升序构造同一状态 → 同哈希
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds: 5_000 });
    players.insert(1, PlayerState { funds: 4_000 });
    let mut queues = BTreeMap::new();
    queues.insert(
        (0, ItemCategory::Building),
        VecDeque::from([
            QueueEntry { item: 4, progress: 300, total: 900 },
            QueueEntry { item: 5, progress: 0, total: 1 },
        ]),
    );
    queues.insert(
        (1, ItemCategory::Infantry),
        VecDeque::from([QueueEntry { item: 6, progress: 12, total: 34 }]),
    );
    let mut entities = BTreeMap::new();
    entities.insert(3, entity_beta());
    entities.insert(7, entity_alpha());
    let ordered = WorldState {
        tick: 42,
        rng: RngState(0xDEAD_BEEF_CAFE_F00D),
        players,
        queues,
        entities,
        map: MapState {
            cells: vec![0, 1, 2, 255, 7],
            ore_amounts: BTreeMap::from([((-3, 7), 12_345u32), ((4, 5), 1)]),
        },
        pending_placement: vec![(0, 3), (1, 4)],
        next_entity_id: 9,
    };
    assert_eq!(h0, hash_state(&ordered), "插入顺序不同必须同哈希");

    // ---- 逐字段扰动（每个权威字段至少一次）----
    let mut w = base.clone();
    w.tick += 1;
    assert_ne!(hash_state(&w), h0, "tick 必须进哈希");

    let mut w = base.clone();
    w.rng = RngState(0xDEAD_BEEF_CAFE_F00D ^ 1);
    assert_ne!(hash_state(&w), h0, "rng 状态必须进哈希");

    let mut w = base.clone();
    w.players.get_mut(&0).unwrap().funds += 1;
    assert_ne!(hash_state(&w), h0, "player.funds 必须进哈希");

    let mut w = base.clone();
    w.players.insert(2, PlayerState { funds: 0 });
    assert_ne!(hash_state(&w), h0, "玩家集合（键/基数）必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().id = 4;
    assert_ne!(hash_state(&w), h0, "entity.id 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().owner = 1;
    assert_ne!(hash_state(&w), h0, "entity.owner 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().kind = 2;
    assert_ne!(hash_state(&w), h0, "entity.kind 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().pos_x = Fixed(1);
    assert_ne!(hash_state(&w), h0, "entity.pos_x 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().pos_y = Fixed(1);
    assert_ne!(hash_state(&w), h0, "entity.pos_y 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().hp = 12_799;
    assert_ne!(hash_state(&w), h0, "entity.hp 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().move_int.path_param = 1;
    assert_ne!(hash_state(&w), h0, "move_int.path_param 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().order = Some(CommandKind::Stop { units: vec![] });
    assert_ne!(hash_state(&w), h0, "entity.order 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().deploy = Some(DeployState::McvMobile);
    assert_ne!(hash_state(&w), h0, "entity.deploy 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().miner =
        Some(MinerState { override_active: false, load: 1, target_ore: None, phase: MinerPhase::Mining });
    assert_ne!(hash_state(&w), h0, "entity.miner 必须进哈希");

    let mut w = base.clone();
    w.entities.remove(&7);
    assert_ne!(hash_state(&w), h0, "实体集合（键/基数）必须进哈希");

    let mut w = base.clone();
    w.map.cells[0] ^= 1;
    assert_ne!(hash_state(&w), h0, "map.cells 必须进哈希");

    let mut w = base.clone();
    w.map.ore_amounts.insert((0, 0), 9);
    assert_ne!(hash_state(&w), h0, "map.ore_amounts 必须进哈希");

    // ---- CommandKind 全变体（含 Mine 的 None/Some、选择集 units 载荷）两两不同哈希：枚举标签与载荷都进哈希 ----
    let kinds = [
        CommandKind::Move { units: vec![1, 2], to: GridPos { x: 2, y: 3 } },
        CommandKind::Move { units: vec![1, 2], to: GridPos { x: 3, y: 3 } },
        CommandKind::Move { units: vec![2, 1], to: GridPos { x: 2, y: 3 } },
        CommandKind::Move { units: vec![], to: GridPos { x: 2, y: 3 } },
        CommandKind::Attack { units: vec![4], target: 9 },
        CommandKind::Attack { units: vec![], target: 9 },
        CommandKind::Attack { units: vec![4], target: 8 },
        CommandKind::Stop { units: vec![] },
        CommandKind::Stop { units: vec![3] },
        CommandKind::Deploy { unit: 7 },
        CommandKind::Deploy { unit: 8 },
        CommandKind::CancelDeploy { unit: 7 },
        CommandKind::Build { item: 1 },
        CommandKind::Place { item: 1, at: GridPos { x: 1, y: 1 } },
        CommandKind::Train { item: 1 },
        CommandKind::SetRally { at: GridPos { x: 1, y: 1 } },
        CommandKind::Mine { units: vec![], target: None },
        CommandKind::Mine { units: vec![5], target: None },
        CommandKind::Mine { units: vec![5], target: Some(GridPos { x: 9, y: 0 }) },
        CommandKind::Mine { units: vec![5], target: Some(GridPos { x: 0, y: 9 }) },
        CommandKind::Resign,
    ];
    for (i, ki) in kinds.iter().enumerate() {
        for kj in &kinds[i + 1..] {
            let mut a = base.clone();
            a.entities.get_mut(&7).unwrap().order = Some(ki.clone());
            let mut b = base.clone();
            b.entities.get_mut(&7).unwrap().order = Some(kj.clone());
            assert_ne!(
                hash_state(&a),
                hash_state(&b),
                "CommandKind 变体必须两两不同哈希: {ki:?} vs {kj:?}"
            );
        }
    }
}

/// 规约 M0-UNIT 3（Task 9 扩展）：`Entity.deploy` 是权威字段，必须进哈希——
/// 逐变体扰动必变哈希，且全取值两两不同哈希（标签、`progress`/`from_item` 载荷、
/// `None`/`Some` 区分都进编码）。
#[test]
fn test_deploy_state_in_state_hash() {
    let base = baseline(); // 实体 3 的 deploy = Some(BuildingUnderConstruction { progress: 5, from_item: 1 })
    let h0 = hash_state(&base);

    // 逐变体扰动（与基准不同必变哈希；`progress`、`from_item` 各扰动一次）
    for v in [
        Some(DeployState::McvMobile),
        Some(DeployState::BuildingUnderConstruction { progress: 6, from_item: 1 }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 2 }),
        Some(DeployState::BuildingComplete { from_item: 1 }),
        None,
    ] {
        let mut w = base.clone();
        w.entities.get_mut(&3).unwrap().deploy = v;
        assert_ne!(hash_state(&w), h0, "扰动 deploy 必须变哈希: {v:?}");
    }

    // 全取值两两不同哈希（编码单射：含 progress/from_item 载荷 ±1、None/Some 区分）
    let variants = [
        None,
        Some(DeployState::McvMobile),
        Some(DeployState::BuildingUnderConstruction { progress: 0, from_item: 1 }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 1 }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 2 }),
        Some(DeployState::BuildingComplete { from_item: 1 }),
        Some(DeployState::BuildingComplete { from_item: 2 }),
    ];
    for (i, a) in variants.iter().enumerate() {
        for b in &variants[i + 1..] {
            let mut wa = base.clone();
            wa.entities.get_mut(&3).unwrap().deploy = *a;
            let mut wb = base.clone();
            wb.entities.get_mut(&3).unwrap().deploy = *b;
            assert_ne!(
                hash_state(&wa),
                hash_state(&wb),
                "DeployState 取值必须两两不同哈希: {a:?} vs {b:?}"
            );
        }
    }
}

/// 规约 M0-UNIT 3：移动积分器余数是权威状态，必须进哈希。
#[test]
fn test_integrator_remainder_in_state_hash() {
    let base = baseline();
    let h0 = hash_state(&base);

    // 只改 remainder（其余字段全不动）→ 哈希必变
    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().move_int.remainder = Fixed(1);
    assert_ne!(hash_state(&w), h0, "move_int.remainder 必须进哈希");

    // 同 path_param、不同 remainder → 哈希不同；±1 不得混淆
    let mut a = baseline();
    a.entities.get_mut(&3).unwrap().move_int.remainder = Fixed(-1);
    let mut b = baseline();
    b.entities.get_mut(&3).unwrap().move_int.remainder = Fixed(1);
    assert_ne!(hash_state(&a), hash_state(&b), "±remainder 必须区分");

    // 负余数不得与同绝对值正余数混淆（符号位进哈希）
    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().move_int.remainder = Fixed(7);
    assert_ne!(hash_state(&w), h0, "remainder 符号位必须进哈希");
}

/// 规约 M0-UNIT 3（Task 10 扩展）：`Entity.miner`（override 标志/载量/目标矿格/工作阶段）
/// 与 `MapState.ore_amounts`（矿脉储量）都是权威字段，必须进哈希——逐字段扰动必变，
/// 且 MinerState 全取值两两不同哈希（标签、载荷、None/Some 区分都进编码）。
#[test]
fn test_miner_state_and_ore_reserves_in_state_hash() {
    let base = baseline(); // 实体 7 带代表值 MinerState
    let h0 = hash_state(&base);

    // ---- Entity.miner 逐字段扰动 ----
    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().override_active = false;
    assert_ne!(hash_state(&w), h0, "miner.override_active 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().load = 4;
    assert_ne!(hash_state(&w), h0, "miner.load 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().target_ore = Some((2, 4));
    assert_ne!(hash_state(&w), h0, "miner.target_ore 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().phase = MinerPhase::Mining;
    assert_ne!(hash_state(&w), h0, "miner.phase 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner = None;
    assert_ne!(hash_state(&w), h0, "miner None/Some 区分必须进哈希");

    // ---- MinerState 全取值两两不同哈希（编码单射：override/load/目标格 ±1/四阶段）----
    let variants = [
        None,
        Some(MinerState { override_active: false, load: 0, target_ore: None, phase: MinerPhase::Idle }),
        Some(MinerState { override_active: true, load: 0, target_ore: None, phase: MinerPhase::Idle }),
        Some(MinerState { override_active: false, load: 1, target_ore: None, phase: MinerPhase::Idle }),
        Some(MinerState { override_active: false, load: 0, target_ore: Some((2, 3)), phase: MinerPhase::Idle }),
        Some(MinerState { override_active: false, load: 0, target_ore: Some((2, 4)), phase: MinerPhase::Idle }),
        Some(MinerState { override_active: false, load: 0, target_ore: Some((3, 3)), phase: MinerPhase::Idle }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, phase: MinerPhase::TravelingToOre { ticks_left: 0 } }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, phase: MinerPhase::TravelingToOre { ticks_left: 4 } }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, phase: MinerPhase::Mining }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, phase: MinerPhase::TravelingToRefinery { ticks_left: 0 } }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, phase: MinerPhase::TravelingToRefinery { ticks_left: 4 } }),
    ];
    for (i, a) in variants.iter().enumerate() {
        for b in &variants[i + 1..] {
            let mut wa = base.clone();
            wa.entities.get_mut(&7).unwrap().miner = *a;
            let mut wb = base.clone();
            wb.entities.get_mut(&7).unwrap().miner = *b;
            assert_ne!(
                hash_state(&wa),
                hash_state(&wb),
                "MinerState 取值必须两两不同哈希: {a:?} vs {b:?}"
            );
        }
    }

    // ---- MapState.ore_amounts：键/值/基数/坐标符号都进哈希 ----
    let mut w = base.clone();
    *w.map.ore_amounts.get_mut(&(4, 5)).unwrap() += 1;
    assert_ne!(hash_state(&w), h0, "ore_amounts 值必须进哈希");

    let mut w = base.clone();
    w.map.ore_amounts.insert((-9, -9), 7);
    assert_ne!(hash_state(&w), h0, "ore_amounts 键（键集）必须进哈希");

    let mut w = base.clone();
    w.map.ore_amounts.remove(&(-3, 7));
    assert_ne!(hash_state(&w), h0, "ore_amounts 采空移除（基数）必须进哈希");

    let mut w = base.clone();
    w.map.ore_amounts.insert((3, 7), 12_345);
    assert_ne!(hash_state(&w), h0, "ore_amounts 坐标符号位必须进哈希");
}

/// 规约 M0-UNIT 3（Task 12 扩展 + 预审修正）：生产队列（键 = 席位 × 类别、
/// 各队列的 item/进度/总量）、`pending_placement`（完成未放置建筑）与
/// `next_entity_id`（实体 id 分配水位）都是权威字段，必须进哈希——逐字段扰动
/// 必变，队列 FIFO 序与完成序（Vec 序）同样是权威状态（顺序变化必变哈希）。
#[test]
fn test_production_queue_and_pending_placement_in_state_hash() {
    let base = baseline(); // 席位 0 建筑队列两条 + 席位 1 步兵队列一条 + pending 两条 + 水位 9
    let h0 = hash_state(&base);

    // ---- 队列条目逐字段（item / 进度 / 总量）----
    let mut w = base.clone();
    w.queues.get_mut(&(0, ItemCategory::Building)).unwrap()[0].item += 1;
    assert_ne!(hash_state(&w), h0, "queue.item 必须进哈希");

    let mut w = base.clone();
    w.queues.get_mut(&(0, ItemCategory::Building)).unwrap()[0].progress += 1;
    assert_ne!(hash_state(&w), h0, "queue.progress 必须进哈希");

    let mut w = base.clone();
    w.queues.get_mut(&(0, ItemCategory::Building)).unwrap()[0].total += 1;
    assert_ne!(hash_state(&w), h0, "queue.total 必须进哈希");

    // ---- 队列基数与生产序（FIFO 序即权威状态）----
    let mut w = base.clone();
    w.queues.get_mut(&(0, ItemCategory::Building)).unwrap().pop_front();
    assert_ne!(hash_state(&w), h0, "队列基数（出队）必须进哈希");

    let mut w = base.clone();
    w.queues.remove(&(1, ItemCategory::Infantry));
    assert_ne!(hash_state(&w), h0, "空/非空队列区分必须进哈希");

    let mut w = base.clone();
    w.queues.get_mut(&(0, ItemCategory::Building)).unwrap().swap(0, 1);
    assert_ne!(hash_state(&w), h0, "队列 FIFO 序必须进哈希");

    // ---- 队列键 = (席位, 类别)：类别键/席位键都必须进哈希（同条目换键必变）----
    let mut w = base.clone();
    let entry = w.queues.remove(&(0, ItemCategory::Building)).unwrap();
    w.queues.insert((0, ItemCategory::Vehicle), entry);
    assert_ne!(hash_state(&w), h0, "队列类别键必须进哈希");

    let mut w = base.clone();
    let entry = w.queues.remove(&(1, ItemCategory::Infantry)).unwrap();
    w.queues.insert((0, ItemCategory::Infantry), entry);
    assert_ne!(hash_state(&w), h0, "队列席位键必须进哈希");

    // ---- pending_placement：条目值 / 完成序 / 基数 ----
    let mut w = base.clone();
    w.pending_placement[0].1 += 1;
    assert_ne!(hash_state(&w), h0, "pending_placement 条目必须进哈希");

    let mut w = base.clone();
    w.pending_placement.swap(0, 1);
    assert_ne!(hash_state(&w), h0, "pending_placement 完成序（Vec 序）必须进哈希");

    let mut w = base.clone();
    w.pending_placement.push((0, 3));
    assert_ne!(hash_state(&w), h0, "pending_placement 基数（新增）必须进哈希");

    let mut w = base.clone();
    w.pending_placement.remove(0);
    assert_ne!(hash_state(&w), h0, "pending_placement 基数（消除）必须进哈希");

    // ---- 实体 id 分配水位 ----
    let mut w = base.clone();
    w.next_entity_id += 1;
    assert_ne!(hash_state(&w), h0, "next_entity_id 必须进哈希");
}

/// 规约 M0-UNIT 4：日志游标不是世界状态，绝不进哈希。
/// 结构证明（编译期）：
/// 1. `hash_state` 只接受 `&WorldState` 一个参数——签名若带游标参数，本测试无法编译；
/// 2. `WorldState` / `Entity` / `MoveIntegrator` **穷举解构（无 `..`）**——任何新增字段
///    （包括藏进来的日志游标）都会让本测试编译失败，逼迫维护者来此表态。
#[test]
fn test_log_cursor_not_in_world_hash() {
    let w = baseline();
    // 编译期：若 hash_state 签名含游标参数，本行无法编译
    let h: [u8; 32] = hash_state(&w);

    // 编译期：穷举解构证明 WorldState 恰有这八个字段、无日志游标
    let WorldState { tick, rng, players, queues, entities, map, pending_placement, next_entity_id } =
        w;
    let RngState(_rng_state) = rng;
    let _ = (tick, players, queues, map, pending_placement, next_entity_id);
    let e = entities.get(&3).unwrap();
    let Entity { id: _, owner: _, kind: _, pos_x: _, pos_y: _, hp: _, move_int, order: _, deploy: _, miner: _ } = e;
    let MoveIntegrator { path_param: _, remainder: _ } = move_int;

    // 运行期：哈希只依赖世界状态本身
    assert_eq!(h, hash_state(&baseline()), "同状态必须同哈希");
    let mut w2 = baseline();
    w2.tick += 1;
    assert_ne!(hash_state(&w2), h);
}

/// 编译期标记 trait：只有整数类型有实现，浮点类型没有——
/// 谁把浮点塞进权威状态字段，下面的 `assert_no_float` 就编译不过。
trait NoFloat {}
impl NoFloat for i8 {}
impl NoFloat for i16 {}
impl NoFloat for i32 {}
impl NoFloat for i64 {}
impl NoFloat for u8 {}
impl NoFloat for u16 {}
impl NoFloat for u32 {}
impl NoFloat for u64 {}
fn assert_no_float<T: NoFloat>(_: &T) {}

/// 规约 M0-UNIT 6：权威状态禁浮点。
/// 双重结构证明：
/// 1. **编译期**：穷举解构（无 `..`）+ 逐字段 `NoFloat` 约束——字段换浮点编译失败，
///    新增字段解构失败逼迫维护者看到它；
/// 2. **源码扫描**：权威状态相关源文件去掉行注释后不得出现浮点类型名（`f32`/`f64`）。
#[test]
fn test_forbid_float_in_authoritative_state() {
    // (1) 编译期：逐字段整数约束
    let w = baseline();
    let WorldState { tick, rng, players, queues, entities, map, pending_placement, next_entity_id } =
        w;
    assert_no_float(&tick);
    assert_no_float(&next_entity_id);
    let RngState(rng_state) = rng;
    assert_no_float(&rng_state);
    for p in players.values() {
        let PlayerState { funds } = p;
        assert_no_float(funds);
    }
    // 生产队列：键 = (席位 u8, 类别枚举) + 条目整数字段。
    for ((player, _category), queue) in &queues {
        assert_no_float(player);
        for q in queue {
            let QueueEntry { item, progress, total } = q;
            assert_no_float(item);
            assert_no_float(progress);
            assert_no_float(total);
        }
    }
    for &(player, item) in &pending_placement {
        assert_no_float(&player);
        assert_no_float(&item);
    }
    for e in entities.values() {
        let Entity { id, owner, kind, pos_x, pos_y, hp, move_int, order: _, deploy, miner } = e;
        assert_no_float(id);
        assert_no_float(owner);
        assert_no_float(kind);
        assert_no_float(&pos_x.0);
        assert_no_float(&pos_y.0);
        assert_no_float(hp);
        let MoveIntegrator { path_param, remainder } = move_int;
        assert_no_float(path_param);
        assert_no_float(&remainder.0);
        match deploy {
            None | Some(DeployState::McvMobile) => {}
            Some(DeployState::BuildingUnderConstruction { progress, from_item }) => {
                assert_no_float(progress);
                assert_no_float(from_item);
            }
            Some(DeployState::BuildingComplete { from_item }) => assert_no_float(from_item),
        }
        match miner {
            None => {}
            Some(MinerState { override_active: _, load, target_ore, phase }) => {
                assert_no_float(load);
                match target_ore {
                    None => {}
                    Some((x, y)) => {
                        assert_no_float(x);
                        assert_no_float(y);
                    }
                }
                match phase {
                    MinerPhase::Idle | MinerPhase::Mining => {}
                    MinerPhase::TravelingToOre { ticks_left }
                    | MinerPhase::TravelingToRefinery { ticks_left } => assert_no_float(ticks_left),
                }
            }
        }
    }
    let MapState { cells, ore_amounts } = map;
    for c in &cells {
        assert_no_float(c);
    }
    for (&(x, y), &amount) in &ore_amounts {
        assert_no_float(&x);
        assert_no_float(&y);
        assert_no_float(&amount);
    }

    // (2) 源码扫描：注释里允许出现字样；代码里出现浮点类型名即红
    for src in [
        include_str!("../../src/state.rs"),
        include_str!("../../src/hash.rs"),
        include_str!("../../src/rng.rs"),
        include_str!("../../src/deploy.rs"),
        include_str!("../../src/economy/mining.rs"),
        include_str!("../../src/economy/production.rs"),
        include_str!("../../../protocol/src/types.rs"),
        include_str!("../../../protocol/src/fixed.rs"),
    ] {
        let code: String = src.lines().map(|l| l.split("//").next().unwrap_or("")).collect();
        assert!(!code.contains("f32"), "权威状态禁 f32（代码含 f32）");
        assert!(!code.contains("f64"), "权威状态禁 f64（代码含 f64）");
    }
}

/// xorshift64*：同初值同序列；0 初值必须能前进（0 是不动点，`next` 内确定性播种）。
#[test]
fn test_rng_deterministic_and_zero_seed_advances() {
    // 同初值 → 同序列（跨运行可复现的前提）
    let mut a = RngState(0xDEAD_BEEF_CAFE_F00D);
    let mut b = RngState(0xDEAD_BEEF_CAFE_F00D);
    let seq_a: Vec<u64> = (0..8).map(|_| a.next()).collect();
    let seq_b: Vec<u64> = (0..8).map(|_| b.next()).collect();
    assert_eq!(seq_a, seq_b, "同初值必须同序列");
    assert!(seq_a.iter().all(|&x| x != 0), "输出不得为 0");

    // 不同初值 → 首输出不同
    assert_ne!(RngState(1).next(), seq_a[0], "不同初值必须不同输出");

    // 0 初值必须前进，且与 ZERO_FIXUP_SEED 播种完全同序列（确定性播种契约）
    let mut z = RngState(0);
    let z_seq: Vec<u64> = (0..8).map(|_| z.next()).collect();
    assert!(z_seq.iter().all(|&x| x != 0), "0 初值不得卡在不动点");
    let mut seeded = RngState(engine::rng::ZERO_FIXUP_SEED);
    let s_seq: Vec<u64> = (0..8).map(|_| seeded.next()).collect();
    assert_eq!(z_seq, s_seq, "0 初值必须等价于 ZERO_FIXUP_SEED 播种");
}

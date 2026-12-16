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
    OrderSummary, PlayerState, QueueEntry, RngState, WorldState,
};
use protocol::{GridPos};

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
        // E1：`Entity.order` 改存 `OrderSummary`（只记做什么，不记同批选择集）。
        order: Some(OrderSummary::Move { to: GridPos { x: 2, y: 3 } }),
        move_target: Some(GridPos { x: 2, y: 3 }),
        // 战斗态代表值（Task 15）：攻击目标 + 攻击冷却。
        attack_target: Some(3),
        attack_cooldown: 5,
        auto_attack: false,
        repairing: false,
        deploy: Some(DeployState::BuildingComplete { from_item: 2 }),
        // 矿车态代表值（Task 10，真实行程版）：override/载量/目标矿格/目标精炼厂/阶段。
        miner: Some(MinerState {
            override_active: true,
            load: 3,
            target_ore: Some((2, 3)),
            target_refinery: Some(5),
            phase: MinerPhase::TravelingToOre,
            stuck_ticks: 0,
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
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy: Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 1, orig: GridPos { x: 0, y: 0 } }),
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
        VecDeque::from([QueueEntry { item: 6, progress: 12, total: 34, paid: 0 }]),
    );
    queues.insert(
        (0, ItemCategory::Building),
        VecDeque::from([
            QueueEntry { item: 4, progress: 300, total: 900, paid: 0 },
            QueueEntry { item: 5, progress: 0, total: 1, paid: 0 },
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
        map: MapState::new(5, 1, vec![0, 1, 2, 255, 7], BTreeMap::from([((-3, 7), 12_345u32), ((4, 5), 1)])),
        // 完成未放置建筑（Task 12）：完成序即写入序（Vec 序是权威状态）。
        pending_placement: vec![(0, 3), (1, 4)],
        primary_producer: BTreeMap::new(),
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
            QueueEntry { item: 4, progress: 300, total: 900, paid: 0 },
            QueueEntry { item: 5, progress: 0, total: 1, paid: 0 },
        ]),
    );
    queues.insert(
        (1, ItemCategory::Infantry),
        VecDeque::from([QueueEntry { item: 6, progress: 12, total: 34, paid: 0 }]),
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
        map: MapState::new(5, 1, vec![0, 1, 2, 255, 7], BTreeMap::from([((-3, 7), 12_345u32), ((4, 5), 1)])),
        pending_placement: vec![(0, 3), (1, 4)],
        primary_producer: BTreeMap::new(),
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
    // E1：order 类型改为 OrderSummary（不再存 CommandKind 选择集）。
    w.entities.get_mut(&3).unwrap().order = Some(OrderSummary::Stop);
    assert_ne!(hash_state(&w), h0, "entity.order 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().move_target = Some(GridPos { x: 9, y: 9 });
    assert_ne!(hash_state(&w), h0, "entity.move_target 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().move_target = None;
    assert_ne!(hash_state(&w), h0, "move_target None/Some 区分必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().attack_target = Some(3);
    assert_ne!(hash_state(&w), h0, "entity.attack_target 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().attack_target = None;
    assert_ne!(hash_state(&w), h0, "attack_target None/Some 区分必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().attack_cooldown = 6;
    assert_ne!(hash_state(&w), h0, "entity.attack_cooldown 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().deploy = Some(DeployState::McvMobile);
    assert_ne!(hash_state(&w), h0, "entity.deploy 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().miner =
        Some(MinerState { override_active: false, load: 1, target_ore: None, target_refinery: None, phase: MinerPhase::Mining, stuck_ticks: 0 });
    assert_ne!(hash_state(&w), h0, "entity.miner 必须进哈希");

    let mut w = base.clone();
    w.entities.remove(&7);
    assert_ne!(hash_state(&w), h0, "实体集合（键/基数）必须进哈希");

    let mut w = base.clone();
    // E10：改可走性后必须重算摘要（cells_digest 入哈希替代逐字节 cells）。
    w.map.cells[0] ^= 1;
    w.map.recompute_cells_digest();
    assert_ne!(hash_state(&w), h0, "map.cells 必须进哈希");

    let mut w = base.clone();
    w.map.w = 6;
    assert_ne!(hash_state(&w), h0, "map.w 必须进哈希");

    let mut w = base.clone();
    w.map.h = 2;
    assert_ne!(hash_state(&w), h0, "map.h 必须进哈希");

    let mut w = base.clone();
    w.map.ore_amounts.insert((0, 0), 9);
    assert_ne!(hash_state(&w), h0, "map.ore_amounts 必须进哈希");

    // E1：`Entity.order` 改存 `OrderSummary`（不存 CommandKind 选择集）；
    // 原先对 CommandKind 全变体的哈希穷举改为 OrderSummary 全变体。
}

/// E1：`OrderSummary` 全变体（含 Move 目标格、Attack 目标、Mine 的 None/Some）两两不同哈希。
#[test]
fn test_order_summary_variants_change_hash() {
    let base = baseline();
    let variants = [
        None,
        Some(OrderSummary::Move { to: GridPos { x: 1, y: 1 } }),
        Some(OrderSummary::Move { to: GridPos { x: 1, y: 2 } }),
        Some(OrderSummary::Attack { target: 5 }),
        Some(OrderSummary::Stop),
        Some(OrderSummary::Mine { target: None }),
        Some(OrderSummary::Mine { target: Some(GridPos { x: 3, y: 3 }) }),
    ];
    let mut hashes = Vec::new();
    for v in &variants {
        let mut w = base.clone();
        w.entities.get_mut(&3).unwrap().order = v.clone();
        hashes.push(hash_state(&w));
    }
    for i in 0..hashes.len() {
        for j in i + 1..hashes.len() {
            assert_ne!(hashes[i], hashes[j], "OrderSummary 变体必须两两不同哈希: {:?} vs {:?}", variants[i], variants[j]);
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
        Some(DeployState::BuildingUnderConstruction { progress: 6, from_item: 1, orig: GridPos { x: 0, y: 0 } }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 2, orig: GridPos { x: 0, y: 0 } }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 1, orig: GridPos { x: 1, y: 0 } }),
        Some(DeployState::BuildingComplete { from_item: 1 }),
        None,
    ] {
        let mut w = base.clone();
        w.entities.get_mut(&3).unwrap().deploy = v;
        assert_ne!(hash_state(&w), h0, "扰动 deploy 必须变哈希: {v:?}");
    }

    // 全取值两两不同哈希（编码单射：含 progress/from_item/orig 载荷 ±1、None/Some 区分）
    let variants = [
        None,
        Some(DeployState::McvMobile),
        Some(DeployState::BuildingUnderConstruction { progress: 0, from_item: 1, orig: GridPos { x: 0, y: 0 } }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 1, orig: GridPos { x: 0, y: 0 } }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 2, orig: GridPos { x: 0, y: 0 } }),
        Some(DeployState::BuildingUnderConstruction { progress: 5, from_item: 1, orig: GridPos { x: 1, y: 0 } }),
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

/// 规约 M0-UNIT 3（Task 15 扩展）：`Entity.attack_target`（攻击目标）与
/// `Entity.attack_cooldown`（攻击冷却）是权威字段，必须进哈希——逐字段扰动必变，
/// 且 `attack_target` 全取值两两不同哈希（None/Some 区分与载荷都进编码）。
#[test]
fn test_attack_fields_in_state_hash() {
    let base = baseline(); // 实体 7: attack_target = Some(3)、attack_cooldown = 5
    let h0 = hash_state(&base);

    // 逐字段扰动（与基准不同必变哈希；基准 = 实体 7 attack_target = Some(3)）
    for v in [None, Some(4)] {
        let mut w = base.clone();
        w.entities.get_mut(&7).unwrap().attack_target = v;
        assert_ne!(hash_state(&w), h0, "扰动 attack_target 必须变哈希: {v:?}");
    }
    let mut w = base.clone();
    w.entities.get_mut(&3).unwrap().attack_target = Some(3);
    assert_ne!(hash_state(&w), h0, "扰动 attack_target 必须变哈希（实体 3）");
    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().attack_cooldown = 4;
    assert_ne!(hash_state(&w), h0, "attack_cooldown ±1 必须变哈希");
    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().attack_cooldown = 0;
    assert_ne!(hash_state(&w), h0, "attack_cooldown 归零必须变哈希");

    // 全取值两两不同哈希（编码单射：None/Some 区分与 target 载荷）
    let variants: [Option<u64>; 4] = [None, Some(0), Some(3), Some(4)];
    for (i, a) in variants.iter().enumerate() {
        for b in &variants[i + 1..] {
            let mut wa = base.clone();
            wa.entities.get_mut(&7).unwrap().attack_target = *a;
            let mut wb = base.clone();
            wb.entities.get_mut(&7).unwrap().attack_target = *b;
            assert_ne!(
                hash_state(&wa),
                hash_state(&wb),
                "attack_target 取值必须两两不同哈希: {a:?} vs {b:?}"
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
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().target_refinery = None;
    assert_ne!(hash_state(&w), h0, "miner.target_refinery 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().target_refinery = Some(6);
    assert_ne!(hash_state(&w), h0, "miner.target_refinery 载荷必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().phase = MinerPhase::Mining;
    assert_ne!(hash_state(&w), h0, "miner.phase 必须进哈希");

    // E3：stuck_ticks 新权威字段入哈希。
    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner.as_mut().unwrap().stuck_ticks = 1;
    assert_ne!(hash_state(&w), h0, "miner.stuck_ticks 必须进哈希");

    let mut w = base.clone();
    w.entities.get_mut(&7).unwrap().miner = None;
    assert_ne!(hash_state(&w), h0, "miner None/Some 区分必须进哈希");

    // ---- MinerState 全取值两两不同哈希（编码单射：override/load/目标格 ±1/精炼厂 ±1/四阶段；E3 含 stuck_ticks）----
    let variants = [
        None,
        Some(MinerState { override_active: false, load: 0, target_ore: None, target_refinery: None, phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: true, load: 0, target_ore: None, target_refinery: None, phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 1, target_ore: None, target_refinery: None, phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: Some((2, 3)), target_refinery: None, phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: Some((2, 4)), target_refinery: None, phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: Some((3, 3)), target_refinery: None, phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, target_refinery: Some(5), phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, target_refinery: Some(6), phase: MinerPhase::Idle, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, target_refinery: None, phase: MinerPhase::TravelingToOre, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, target_refinery: None, phase: MinerPhase::Mining, stuck_ticks: 0 }),
        Some(MinerState { override_active: false, load: 0, target_ore: None, target_refinery: None, phase: MinerPhase::TravelingToRefinery, stuck_ticks: 0 }),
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

// ===========================================================================
// E10（审查 O3）：哈希域 v15 + 静态地形层摘要
// ===========================================================================

/// 两份独立构造、cells 内容相同的世界：哈希相同（摘要只依赖内容）。
#[test]
fn test_hash_independent_of_cells_copy() {
    let a = open_map(8, 8);
    let b = MapState::new(8, 8, a.cells.clone(), BTreeMap::new());
    let wa = move_world(a, runner(1, 0, 0, None));
    let wb = move_world(b, runner(1, 0, 0, None));
    assert_eq!(hash_state(&wa), hash_state(&wb), "同 cells 内容必须同哈希");
}

/// 改一格可走性（并重算摘要）→ 哈希不同。
#[test]
fn test_hash_changes_when_cell_walkability_changes() {
    let mut w = move_world(open_map(4, 4), runner(1, 0, 0, None));
    let h = hash_state(&w);
    w.map.cells[0] = 0;
    w.map.recompute_cells_digest();
    assert_ne!(hash_state(&w), h, "cells 可走性变化必须改变哈希");
}

/// 哈希域为 v16（防御建筑独立队列）。
#[test]
fn test_domain_is_v16() {
    assert_eq!(engine::hash::DOMAIN, b"ra2-world-state-v16");
}

/// 规约 M0-UNIT 4：日志游标不是世界状态，绝不进哈希。
/// 结构证明（编译期）：
/// 1. `hash_state` 只接受 `&WorldState` 一个参数——签名若带游标参数，本测试无法编译；
/// 2. `WorldState` / `Entity` / `MoveIntegrator` **穷举解构（无 `..`）**——任何新增字段
///    （包括藏进来的日志游标）都会让本测试编译失败，逼迫维护者来此表态。
#[test]
fn test_log_cursor_not_in_world_hash() {
    let w = baseline();
    // 编译期：若 hash_state 签名含游标参数，本行无法编译（E6/E3：deploy/miner 新字段已在上方解构补齐）
    let h: [u8; 32] = hash_state(&w);

    // 编译期：穷举解构证明 WorldState 恰有这八个字段、无日志游标
    let WorldState { tick, rng, players, queues, entities, map, pending_placement, next_entity_id, .. } =
        w;
    let RngState(_rng_state) = rng;
    let _ = (tick, players, queues, map, pending_placement, next_entity_id);
    let e = entities.get(&3).unwrap();
    let Entity { id: _, owner: _, kind: _, pos_x: _, pos_y: _, hp: _, move_int, order: _, move_target: _, attack_target: _, attack_cooldown: _, deploy: _, miner: _, .. } = e;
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
    let WorldState { tick, rng, players, queues, entities, map, pending_placement, next_entity_id, .. } =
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
            let QueueEntry { item, progress, total, .. } = q;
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
        let Entity { id, owner, kind, pos_x, pos_y, hp, move_int, order: _, move_target, attack_target, attack_cooldown, deploy, miner, .. } = e;
        assert_no_float(id);
        assert_no_float(owner);
        assert_no_float(kind);
        assert_no_float(&pos_x.0);
        assert_no_float(&pos_y.0);
        assert_no_float(hp);
        let MoveIntegrator { path_param, remainder } = move_int;
        assert_no_float(path_param);
        assert_no_float(&remainder.0);
        match move_target {
            None => {}
            Some(g) => {
                assert_no_float(&g.x);
                assert_no_float(&g.y);
            }
        }
        match attack_target {
            None => {}
            Some(t) => assert_no_float(t),
        }
        assert_no_float(attack_cooldown);
        match deploy {
            None | Some(DeployState::McvMobile) => {}
            Some(DeployState::BuildingUnderConstruction { progress, from_item, orig }) => {
                assert_no_float(progress);
                assert_no_float(from_item);
                assert_no_float(&orig.x);
                assert_no_float(&orig.y);
            }
            Some(DeployState::BuildingComplete { from_item }) => assert_no_float(from_item),
        }
        match miner {
            None => {}
            Some(MinerState { override_active: _, load, target_ore, target_refinery, phase, stuck_ticks: _ }) => {
                assert_no_float(load);
                match target_ore {
                    None => {}
                    Some((x, y)) => {
                        assert_no_float(x);
                        assert_no_float(y);
                    }
                }
                match target_refinery {
                    None => {}
                    Some(id) => assert_no_float(id),
                }
                match phase {
                    MinerPhase::Idle
                    | MinerPhase::TravelingToOre
                    | MinerPhase::Mining
                    | MinerPhase::TravelingToRefinery => {}
                }
            }
        }
    }
    let MapState { w, h, cells, ore_amounts, cells_digest: _ } = map;
    assert_no_float(&w);
    assert_no_float(&h);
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
        include_str!("../../src/move_/path.rs"),
        include_str!("../../src/move_/integrator.rs"),
        include_str!("../../src/combat.rs"),
        include_str!("../../src/economy/mining.rs"),
        include_str!("../../src/economy/production.rs"),
        include_str!("../../src/lifecycle.rs"),
        include_str!("../../../protocol/src/types.rs"),
        include_str!("../../../protocol/src/fixed.rs"),
    ] {
        let code: String = src.lines().map(|l| l.split("//").next().unwrap_or("")).collect();
        assert!(!code.contains("f32"), "权威状态禁 f32（代码含 f32）");
        assert!(!code.contains("f64"), "权威状态禁 f64（代码含 f64）");
    }
}

// ===========================================================================
// Task 14：确定性寻路 + 移动积分器
// ===========================================================================

use engine::{cell_at, find_path, step_movement, Ruleset};
use protocol::COORD_SCALE;

/// 移动测试规则表：单条目 runner（`speed` = Q10 定点「格/tick」）。
fn move_rules_with_speed(speed: i64) -> Ruleset {
    Ruleset::from_toml(&format!(
        "build_radius = 8\nmax_queue_per_category = 100\nproduction_rate_permille = 4000\n[[items]]\nid = 1\nname = \"runner\"\nbuild_time = 1\nfootprint = [1, 1]\nhp = 100\ncost = 0\npower = 0\ncategory = \"vehicle\"\nspeed = {speed}\n"
    ))
    .expect("移动测试规则表应可加载")
}

/// 开阔可走图（w×h 全可走）。
fn open_map(w: u32, h: u32) -> MapState {
    MapState::new(w, h, vec![1; (w * h) as usize], BTreeMap::new())
}

/// 带障碍的图：`blocked` 为不可走格列表（其余可走）。
fn map_with(w: u32, h: u32, blocked: &[(i32, i32)]) -> MapState {
    let mut m = open_map(w, h);
    for &(x, y) in blocked {
        m.cells[(y as u32 * w + x as u32) as usize] = 0;
    }
    m.recompute_cells_digest();
    m
}

/// 移动测试实体（kind 1 = runner 条目；无部署/矿车/战斗态）。
fn runner(id: u64, x: i64, y: i64, target: Option<GridPos>) -> Entity {
    Entity {
        id,
        owner: 0,
        kind: 1,
        pos_x: Fixed(x),
        pos_y: Fixed(y),
        hp: 100,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        deploy: None,
        miner: None,
        move_target: target,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
    }
}

/// 单实体世界（移动积分器测试用最小世界）。
fn move_world(map: MapState, e: Entity) -> WorldState {
    let mut entities = BTreeMap::new();
    entities.insert(e.id, e);
    WorldState {
        tick: 0,
        rng: RngState(0),
        players: BTreeMap::new(),
        queues: BTreeMap::new(),
        entities,
        map,
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 1,
    }
}

/// 路径代价（正交 1024 / 对角 1448，与寻路/积分器同一常量口径）。
fn path_cost(p: &[GridPos]) -> u64 {
    p.windows(2)
        .map(|w| {
            let dx = (w[1].x - w[0].x).abs();
            let dy = (w[1].y - w[0].y).abs();
            if dx == 1 && dy == 1 {
                1448
            } else {
                1024
            }
        })
        .sum()
}

/// 规约（Task 14 / 设计「确定性寻路」）：对称多解地图 100 次调用路径全等——
/// 等代价 tie-break（**先方向枚举序**；本任务单实体寻路无跨实体竞争，EntityId 序
/// 不适用、写死留档）稳定写死，绝不依赖堆序/迭代序/运行；并钉死具体路线
///（等代价下选哪条 = tie-break 口径，改了必须显式表态）。
#[test]
fn test_deterministic_pathfinding_tie_break() {
    // 对称多解地图：5×5，中央竖墙 x=2（y=1..3），(0,2) → (4,2)：
    // 上下两条绕行路线严格镜像对称、等代价 → 多解。
    let m = map_with(5, 5, &[(2, 1), (2, 2), (2, 3)]);
    let from = GridPos { x: 0, y: 2 };
    let to = GridPos { x: 4, y: 2 };
    let p0 = find_path(&m, from.clone(), to.clone()).expect("绕墙路线应可达");

    // 多解证明：镜像是另一条合法路线、与 p0 不同、等代价。
    let mirrored: Vec<GridPos> = p0.iter().map(|g| GridPos { x: g.x, y: 4 - g.y }).collect();
    assert_ne!(mirrored, p0, "上下绕行必须是两条不同路线（多解前提）");
    for g in &mirrored {
        assert_eq!(m.cells[(g.y as u32 * 5 + g.x as u32) as usize], 1, "镜像路线不得穿墙: {g:?}");
    }
    for w in mirrored.windows(2) {
        let (dx, dy) = ((w[1].x - w[0].x).abs(), (w[1].y - w[0].y).abs());
        assert!(dx <= 1 && dy <= 1 && dx + dy > 0, "镜像路线必须 8 邻接: {w:?}");
    }
    assert_eq!(path_cost(&mirrored), path_cost(&p0), "两条路线必须等代价（多解前提）");

    // 100 次调用路径全等（tie-break 写死，与运行/堆序无关）。
    for i in 0..100 {
        let p = find_path(&m, from.clone(), to.clone()).expect("每次调用都应可达");
        assert_eq!(p, p0, "第 {i} 次调用路径必须全等（tie-break 写死）");
    }

    // 路径合法 + 最优代价 + **钉死具体路线**（方向枚举序 tie-break 的回归锚）。
    assert_eq!(p0.first(), Some(&from), "路径含起点");
    assert_eq!(p0.last(), Some(&to), "路径含终点");
    for w in p0.windows(2) {
        let (dx, dy) = ((w[1].x - w[0].x).abs(), (w[1].y - w[0].y).abs());
        assert!(dx <= 1 && dy <= 1 && dx + dy > 0, "路径必须 8 邻接: {w:?}");
    }
    for g in &p0 {
        assert_eq!(m.cells[(g.y as u32 * 5 + g.x as u32) as usize], 1, "路径不得穿墙: {g:?}");
    }
    assert_eq!(path_cost(&p0), 6992, "绕墙最优代价 = 6992（1024/1448 口径）");
    let expected: Vec<GridPos> = [(0, 2), (1, 1), (1, 0), (2, 0), (3, 0), (3, 1), (4, 2)]
        .iter()
        .map(|&(x, y)| GridPos { x, y })
        .collect();
    assert_eq!(p0, expected, "等代价路线选择写死（先方向枚举序 tie-break）");
}

/// 规约（Task 14 边界钉）：0.5 格/tick 速度（512 定点单位/tick）向东 5 格——
/// 10 tick 恰 5 格；跨格判定 = **`pos.0 / COORD_SCALE` 变化**（`cell_at` 单一
/// 确定性谓词，禁缓存判定位），跨界 tick 恰为 2/4/6/8/10。
#[test]
fn test_move_integrator_cross_grid_deterministic() {
    let rules = move_rules_with_speed(512); // 0.5 格/tick
    let map = open_map(8, 8);
    let mut w = move_world(map, runner(1, 0, 0, Some(GridPos { x: 5, y: 0 })));

    let mut crossings = Vec::new();
    let mut prev_cell = cell_at(w.entities[&1].pos_x, w.entities[&1].pos_y);
    for tick in 1..=10 {
        step_movement(&mut w, &rules);
        let e = &w.entities[&1];
        assert_eq!(e.pos_x, Fixed(512 * tick), "tick {tick} 后 pos_x 必须恰为 0.5 格/tick 累积");
        assert_eq!(e.pos_y, Fixed(0), "向东移动 y 不动");
        let cell = cell_at(e.pos_x, e.pos_y);
        if cell != prev_cell {
            crossings.push(tick);
        }
        prev_cell = cell;
    }
    assert_eq!(crossings, vec![2, 4, 6, 8, 10], "跨格 tick 必须恰为 2/4/6/8/10（pos/COORD_SCALE 谓词）");
    let e = &w.entities[&1];
    assert_eq!(e.pos_x, Fixed(5 * COORD_SCALE), "10 tick 后恰 5 格");
    assert_eq!(e.move_target, None, "到达即停（目标清空）");
    assert_eq!(e.move_int.path_param, 0, "到达清 leg 进度");
    assert_eq!(e.move_int.remainder, Fixed(0), "整格速度无截断积余");
}

/// 规约（设计红线「小增量吞零」+「对最小可动速度加单测」）：最小速度
/// （1 定点单位/tick = 1/1024 格）走对角——每轴乘积 `speed·(1/√2)` 每 tick
/// 截断为 0（**吞零**）；余数累积（`MoveIntegrator.remainder`）保证不吞零：
/// 每轴累计推进 = `floor(tick·724/1024)`，并在恰当时点精确到达。
#[test]
fn test_small_speed_accumulates_without_swallow() {
    let rules = move_rules_with_speed(1); // 最小可动速度：1 定点单位/tick
    let map = open_map(4, 4);
    let mut w = move_world(map, runner(1, 0, 0, Some(GridPos { x: 1, y: 1 })));

    step_movement(&mut w, &rules);
    let e = &w.entities[&1];
    assert_eq!(e.pos_x, Fixed(0), "tick 1 每轴 724/1024 截断为 0（吞零 tick）");
    assert_eq!(e.move_int.remainder, Fixed(724), "截断积余必须入 remainder（不丢）");

    step_movement(&mut w, &rules);
    let e = &w.entities[&1];
    assert_eq!(e.pos_x, Fixed(1), "tick 2 积余结转，每轴推进 1");
    assert_eq!(e.pos_y, Fixed(1), "对角两轴同推进量");

    // 逐 tick 累计 = floor(tick·724/1024)（余数累积、无吞零、无漂移）。
    for _ in 3..=1448 {
        step_movement(&mut w, &rules);
    }
    let e = &w.entities[&1];
    assert_eq!(e.pos_x, Fixed(1023), "1448 tick 后每轴 floor(1448·724/1024) = 1023");
    assert_eq!(e.pos_y, Fixed(1023));
    assert_ne!(e.move_target, None, "尚未到达");

    step_movement(&mut w, &rules);
    let e = &w.entities[&1];
    assert_eq!(e.pos_x, Fixed(1024), "1449 tick 精确到达（钳制落锚点）");
    assert_eq!(e.pos_y, Fixed(1024));
    assert_eq!(e.move_target, None, "到达即停");
    assert_eq!(e.move_int.remainder, Fixed(500), "到达丢弃多余预算，但截断积余严格保留");
}

/// 规约（Task 14 寻路行为）：起点 == 终点单点路径；不可走/越界/不可达 → None；
/// **禁切角**（对角通行要求两正交邻格均可走）；绕障路线合法且最优。
#[test]
fn test_find_path_basics_and_no_corner_cutting() {
    // 起点 = 终点
    let m = open_map(3, 3);
    let p = find_path(&m, GridPos { x: 1, y: 1 }, GridPos { x: 1, y: 1 }).expect("原地应有单点路径");
    assert_eq!(p, vec![GridPos { x: 1, y: 1 }], "起点=终点 → 单点路径");

    // 目标不可走 / 越界 / 起点不可走 → None
    let m = map_with(3, 3, &[(2, 2)]);
    assert_eq!(find_path(&m, GridPos { x: 0, y: 0 }, GridPos { x: 2, y: 2 }), None, "目标不可走 → None");
    assert_eq!(find_path(&m, GridPos { x: 0, y: 0 }, GridPos { x: 3, y: 0 }), None, "目标越界 → None");
    assert_eq!(find_path(&m, GridPos { x: 2, y: 2 }, GridPos { x: 0, y: 0 }), None, "起点不可走 → None");

    // 禁切角：2×2，(1,0)/(0,1) 不可走，(0,0) → (1,1) 不得斜穿
    let m = map_with(2, 2, &[(1, 0), (0, 1)]);
    assert_eq!(find_path(&m, GridPos { x: 0, y: 0 }, GridPos { x: 1, y: 1 }), None, "对角禁切角");

    // 绕障：3×3 中央墙，(0,0) → (2,2) 走合法绕行、代价最优（3496）
    let m = map_with(3, 3, &[(1, 1)]);
    let p = find_path(&m, GridPos { x: 0, y: 0 }, GridPos { x: 2, y: 2 }).expect("绕障应可达");
    for g in &p {
        assert_eq!(m.cells[(g.y as u32 * 3 + g.x as u32) as usize], 1, "路径不得穿墙: {g:?}");
    }
    for w in p.windows(2) {
        let (dx, dy) = ((w[1].x - w[0].x).abs(), (w[1].y - w[0].y).abs());
        assert!(dx <= 1 && dy <= 1 && dx + dy > 0, "路径必须 8 邻接: {w:?}");
    }
    assert_eq!(path_cost(&p), 4096, "绕障最优代价 = 4096（禁切角，纯正交 4 步；对角被墙角封死）");
}

/// 规约（Task 14 积分器边界）：无目标不动（世界不变）；0 速不可动；
/// 已在目标锚点 = 立即到达（余数严格保留）；不可达每 tick 重算、原地不动、目标保留。
#[test]
fn test_step_movement_arrival_and_noop_boundaries() {
    let rules = move_rules_with_speed(512);

    // 无目标：世界不变
    let mut w = move_world(open_map(4, 4), runner(1, 512, 512, None));
    let h0 = hash_state(&w);
    step_movement(&mut w, &rules);
    assert_eq!(hash_state(&w), h0, "无移动目标必须零效果");

    // 0 速（建筑/静止）：不可动、目标保留
    let zero = move_rules_with_speed(0);
    let mut w = move_world(open_map(4, 4), runner(1, 0, 0, Some(GridPos { x: 3, y: 0 })));
    let h0 = hash_state(&w);
    for _ in 0..5 {
        step_movement(&mut w, &zero);
    }
    assert_eq!(hash_state(&w), h0, "0 速必须不可动（含目标字段不动 = 哈希不动）");

    // 已在目标锚点：立即到达、清 leg 进度、**余数严格保留**
    let mut w = move_world(open_map(4, 4), runner(1, 0, 0, Some(GridPos { x: 0, y: 0 })));
    w.entities.get_mut(&1).unwrap().move_int.remainder = Fixed(77);
    w.entities.get_mut(&1).unwrap().move_int.path_param = 5;
    step_movement(&mut w, &rules);
    let e = &w.entities[&1];
    assert_eq!(e.move_target, None, "已在目标 → 立即到达");
    assert_eq!(e.move_int.path_param, 0, "到达清 leg 进度");
    assert_eq!(e.move_int.remainder, Fixed(77), "积余永不丢弃（丢 = 回放分叉）");

    // 不可达（目标不可走）：原地不动、目标保留、每 tick 重算
    let mut w = move_world(map_with(3, 3, &[(2, 2)]), runner(1, 0, 0, Some(GridPos { x: 2, y: 2 })));
    let h0 = hash_state(&w);
    for _ in 0..3 {
        step_movement(&mut w, &rules);
    }
    assert_eq!(w.entities[&1].pos_x, Fixed(0), "不可达必须原地不动");
    assert_eq!(hash_state(&w), h0, "不可达必须零效果（目标保留不改哈希）");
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

// ===========================================================================
// Task 15：伤害定点结算（护甲减伤百分比 trunc 奇对称 + 溢出饱和）
// ===========================================================================

use engine::damage_after_armor;

/// 规约 M2-UNIT combat 1（brief Step 1）：护甲减伤百分比定点 trunc 舍入——
/// `damage × armor_permille / 1000` 向零截断（与 `mul_pct_trunc` 同规）；
/// armor=750‰、damage=3 → 2；负向同规（奇对称）。
#[test]
fn test_damage_fixed_point_trunc_rounding() {
    let _ = take_overflow_event(); // 清残留，保证断言起点干净

    // armor=750‰、damage=3 → 2（3 × 750/1000 = 2.25，trunc 向零）；负向同规
    assert_eq!(damage_after_armor(3, 750), 2, "3 × 750‰ 应为 2");
    assert_eq!(damage_after_armor(-3, 750), -2, "负向同规：-3 × 750‰ 应为 -2");
    assert_eq!(
        damage_after_armor(-3, 750),
        -damage_after_armor(3, 750),
        "trunc 必须奇对称 f(-x) = -f(x)"
    );

    // 边界：无减伤（1000‰）原值、全额格杀（0‰）归零
    assert_eq!(damage_after_armor(7, 1000), 7, "1000‰ = 无减伤");
    assert_eq!(damage_after_armor(7, 0), 0, "0‰ = 全额格杀");

    // 非整除案例同规 trunc 向零（10 × 750/1000 = 7.5 → 7；负向 -7）
    assert_eq!(damage_after_armor(10, 750), 7);
    assert_eq!(damage_after_armor(-10, 750), -7);

    // 溢出饱和 + 溢出事件（统一定点乘除与 mul_pct_trunc 同规）
    assert_eq!(damage_after_armor(i64::MAX, 2000), i64::MAX, "上溢必须饱和到 i64::MAX");
    assert!(take_overflow_event(), "饱和必须置溢出事件（debug 断言位）");
    assert!(!take_overflow_event(), "take 必须读取并清除");
}


// ===========================================================================
// P6 R1：新全局规则字段进 ruleset_hash
// ===========================================================================

#[test]
fn test_ruleset_hash_covers_new_fields() {
    let first = include_str!("../../../../data/factions/first.toml");
    let base = engine::Ruleset::from_toml(first).expect("first.toml");
    let h0 = base.hash();

    let mut r = base.clone();
    r.build_radius += 1;
    assert_ne!(r.hash(), h0, "build_radius 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.max_queue_per_category += 1;
    assert_ne!(r.hash(), h0, "max_queue_per_category 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.production_rate_permille += 1;
    assert_ne!(r.hash(), h0, "production_rate_permille 必须计入 ruleset_hash");
}

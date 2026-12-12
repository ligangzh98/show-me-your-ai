//! 规约 M1 production 1 + M1-INT 2 + 补充断言：生产队列与建筑被毁退款（Task 12）。
//!
//! 用例（规约「production.rs 生产队列」+ 决议 ⑥ 补充断言）：
//! 1. `test_production_building_destroyed_queue_refund_by_progress`（规约 M1
//!    production 1）：生产建筑被毁 → 队列取消、**按剩余进度比例退款**
//!    `refund = cost × (total − progress) / total`（trunc）；席位隔离；单位被毁
//!    不取消队列（v1 建筑判别 = 占地 > 1×1）。
//! 2. `test_production_queue_honor_low_power_penalty_with_floor`（规约 M1-INT 2）：
//!    断电 → 队列进度按非零下限减速但不停；电厂生产可以完成；完成未放置不计
//!    电力（结算不追补）；放置即完成、**下一 tick 电力恢复**。
//! 3. `test_production_queue_speed_modulated_by_power`（决议 ⑥ 补充）：同一条目
//!    两种 power（充足 1000‰ vs 低电 250‰）队列推进速度按 `production_speed_permille`
//!    调制（精确比例 4:1）。
//! 4. `test_completed_building_pending_placement_not_build_means`（决议 ⑥ 补充）：
//!    建筑完成只进 `pending_placement`（完成未放置），**不生成实体**——
//!    「不是建造手段、不否决 rout」的数据结构层面口径；放置即完成（满血、
//!    `deploy: None`）；`apply_place` 错误路径（放不下保留条目 / 无条目）。
//! 5. `test_unit_completion_spawns_entity_with_miner_invariant`（决议 ③）：
//!    单位完成 → 创建 `Entity`（出兵点 = 席位最小 `EntityId` 实体锚点格），
//!    `miner: Some ⟺ mine_ore` 不变量由 `initial_miner_state` 建立。
//! 6. `test_enqueue_deducts_cost_shared_single_queue_and_validation`（决议 ② 钉死
//!    队列结构）：入队一次性扣全款；兵营/车厂共享**席位单队列**（FIFO）；
//!    建造手段类禁产 / 资金不足 / 未知条目 / 未知席位一律 `Err` 且绝不动世界。
//!
//! 夹具口径：真数据表 `data/factions/first.toml`（测试即校验数据文件可加载）；
//! 进度单位 = ‰资金（`total = cost × 1000`），全速 1 tick 推进 1000‰ = 1 资金当量。
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`/`VecDeque`，时间只用逻辑 tick。

use std::collections::{BTreeMap, VecDeque};

use engine::{
    apply_enqueue, apply_place, on_building_destroyed, production_speed_permille, settle_power,
    tick_production, CmdError, Entity, EntityId, Fixed, GridPos, ItemId, MapData, MapState,
    MinerPhase, MoveIntegrator, PlayerId, PlayerState, PowerState, QueueEntry, RngState, Ruleset,
    WorldState, COORD_SCALE, POWER_SUFFICIENT_PERMILLE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const MCV: ItemId = 1;
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;
const MINER: ItemId = 5;
const BARRACKS: ItemId = 6;
const INFANTRY: ItemId = 8;
const VEHICLE: ItemId = 9;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应加载")
}

/// 全空地小图（放置校验用）。
fn map_data() -> MapData {
    let (w, h) = (8u32, 8u32);
    MapData {
        w,
        h,
        walk: vec![1; (w * h) as usize],
        build: vec![1; (w * h) as usize],
        ore: vec![0; (w * h) as usize],
        initial: Vec::new(),
    }
}

/// 实体构造（`pos` = 占地矩形左上角格；「其它」类实体：`deploy`/`miner` 均 `None`）。
fn ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 500,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        deploy: None,
        miner: None,
    }
}

/// 世界：席位 0（资金显式）+ 实体表。
fn world(funds: i64, entities: Vec<Entity>) -> WorldState {
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds, queue: VecDeque::new() });
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        entities: ents,
        map: MapState { cells: Vec::new(), ore_amounts: BTreeMap::new() },
        pending_placement: Vec::new(),
        next_entity_id: 0,
    }
}

/// 充足档电力（单席位）。
fn full_power() -> BTreeMap<PlayerId, PowerState> {
    BTreeMap::from([(0, PowerState { supply: 100, demand: 0 })])
}

// ===========================================================================
// 规约 M1 production 1：生产建筑被毁 → 队列取消 + 按剩余进度比例退款（trunc）
// ===========================================================================

#[test]
fn test_production_building_destroyed_queue_refund_by_progress() {
    let r = rules();
    // 席位 0：一座生产建筑（兵营 2×2）；席位 1 作隔离对照。
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0)]);
    w.players.insert(1, PlayerState { funds: 5_000, queue: VecDeque::new() });

    // 入队即扣全款：infantry 200 + vehicle 700。
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够");
    apply_enqueue(&mut w, &r, 0, VEHICLE).expect("资金足够");
    apply_enqueue(&mut w, &r, 1, INFANTRY).expect("资金足够");
    assert_eq!(w.players[&0].funds, 9_100, "入队一次性扣全款");

    // 全速推进 150 tick：队首 infantry progress = 150_000 / total 200_000（75%）。
    for _ in 0..150 {
        tick_production(&mut w, &r, &full_power());
    }
    assert_eq!(
        w.players[&0].queue[0],
        QueueEntry { item: INFANTRY, progress: 150_000, total: 200_000 }
    );
    // 第二条（vehicle）只推进 1‰——制造 trunc 断言面。
    w.players.get_mut(&0).unwrap().queue[1].progress = 1;

    // 生产建筑（兵营）被毁 → 队列取消 + 逐条按剩余进度比例退款（trunc）。
    on_building_destroyed(&mut w, 1, &r);

    // infantry: 200 × 50_000 / 200_000 = 50；vehicle: 700 × 699_999 / 700_000 = 699（trunc）。
    assert!(w.players[&0].queue.is_empty(), "队列必须整体取消");
    assert_eq!(w.players[&0].funds, 9_100 + 50 + 699, "退款 = cost × 剩余进度 / 总量（trunc）");

    // 席位隔离：席位 1 的队列与资金绝不被波及（其条目仍在推进、无退款）。
    assert_eq!(w.players[&1].queue.len(), 1, "席位 1 队列不受影响");
    assert_eq!(w.players[&1].funds, 4_800, "席位 1 无退款");

    // 单位被毁**不**取消队列（v1 建筑判别 = 占地 > 1×1；单位恒 1×1）。
    apply_enqueue(&mut w, &r, 1, VEHICLE).expect("资金足够");
    w.entities.insert(2, ent(2, 1, INFANTRY, 1, 1));
    on_building_destroyed(&mut w, 2, &r);
    assert_eq!(w.players[&1].queue.len(), 2, "单位被毁不得取消生产队列");
}

// ===========================================================================
// 规约 M1-INT 2：断电减速但不停；电厂生产可以完成；建成下一 tick 电力恢复
// ===========================================================================

#[test]
fn test_production_queue_honor_low_power_penalty_with_floor() {
    let r = rules();
    let m = map_data();
    // 断电场景：只有精炼（−50 耗电）无电厂 → 供给 0、需求 50。
    let mut w = world(1_000, vec![ent(1, 0, REFINERY, 0, 0)]);
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("资金足够"); // −600

    // 低电调制：减速到非零下限 250‰（1/4 速），不归零。
    let power = settle_power(&mut w, &r);
    assert_eq!(production_speed_permille(&power[&0], &r), 250, "断电降档到下限 250‰");
    tick_production(&mut w, &r, &power);
    assert_eq!(w.players[&0].queue[0].progress, 250, "断电按下限推进，不停");

    // 电厂生产可以完成：total 600_000 / 250‰ = 2400 tick（首 tick 已推进 1）。
    for _ in 1..2400 {
        let power = settle_power(&mut w, &r);
        tick_production(&mut w, &r, &power);
    }
    assert!(w.players[&0].queue.is_empty(), "电厂生产可以完成（下限非零）");
    assert_eq!(w.pending_placement, vec![(0, POWER_PLANT)], "建筑完成进 pending_placement");

    // 完成未放置 → 电力未恢复（结算不追补）。
    let power = settle_power(&mut w, &r);
    assert_eq!(production_speed_permille(&power[&0], &r), 250, "未放置不计供给");

    // 放置即完成（满血、deploy: None）→ 下一 tick 结算电力恢复。
    let id = apply_place(&mut w, &m, &r, 0, POWER_PLANT, GridPos { x: 4, y: 4 }).expect("空地可放置");
    let e = &w.entities[&id];
    assert_eq!(e.hp, 750, "放置即完成、满血");
    assert_eq!(e.deploy, None, "普通建筑恒「其它」类（deploy: None）");
    let power = settle_power(&mut w, &r);
    assert_eq!(power[&0].supply, 100, "电厂建成计入供给");
    assert_eq!(
        production_speed_permille(&power[&0], &r),
        POWER_SUFFICIENT_PERMILLE,
        "电厂建成下一 tick 电力恢复"
    );
}

// ===========================================================================
// 决议 ⑥ 补充：低电调制队列速度（同队列两种 power 对比）
// ===========================================================================

#[test]
fn test_production_queue_speed_modulated_by_power() {
    let r = rules();
    let mut w = world(10_000, vec![]);
    w.players.insert(1, PlayerState { funds: 10_000, queue: VecDeque::new() });
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够");
    apply_enqueue(&mut w, &r, 1, INFANTRY).expect("资金足够");

    // 同一条目同一 total：席位 0 充足档（1000‰）、席位 1 低电档（250‰）。
    let power = BTreeMap::from([
        (0, PowerState { supply: 100, demand: 0 }),
        (1, PowerState { supply: 0, demand: 50 }),
    ]);
    for _ in 0..10 {
        tick_production(&mut w, &r, &power);
    }
    assert_eq!(w.players[&0].queue[0].progress, 10_000, "充足档 1000‰/tick");
    assert_eq!(w.players[&1].queue[0].progress, 2_500, "低电档 250‰/tick（下限）");
    // 按席位调制互不影响：同一队列结构、两种速度精确 4:1。
    assert_eq!(
        w.players[&0].queue[0].progress,
        w.players[&1].queue[0].progress * 4,
        "队列推进速度 = production_speed_permille（按席位取 power）"
    );
}

// ===========================================================================
// 决议 ⑥ 补充：建筑完成进 pending_placement（不否决 rout 的数据面）+ 放置
// ===========================================================================

#[test]
fn test_completed_building_pending_placement_not_build_means() {
    let r = rules();
    let m = map_data();
    let mut w = world(10_000, vec![]);
    apply_enqueue(&mut w, &r, 0, BARRACKS).expect("资金足够"); // cost 500 → 500 tick

    for _ in 0..500 {
        tick_production(&mut w, &r, &full_power());
    }

    // 完成未放置：只进 `pending_placement`，**不生成实体**——建造手段只存在于
    // 实体 `deploy` 域，未放置条目连实体都没有，数据结构层面即「不否决 rout」。
    assert!(w.players[&0].queue.is_empty());
    assert_eq!(w.pending_placement, vec![(0, BARRACKS)]);
    assert!(w.entities.is_empty(), "完成未放置不得生成实体（不否决 rout）");

    // 放不下（越界）→ 拒绝且条目保留可重试（Err 路径绝不动世界）。
    let err = apply_place(&mut w, &m, &r, 0, BARRACKS, GridPos { x: 7, y: 7 }).unwrap_err();
    assert!(matches!(err, CmdError::Placement(_)), "放不下报放置错误: {err:?}");
    assert_eq!(w.pending_placement, vec![(0, BARRACKS)], "放不下保留未放置条目");

    // 放置即完成：满血、`deploy: None`（普通建筑恒「其它」类）、条目 FIFO 消除。
    let id = apply_place(&mut w, &m, &r, 0, BARRACKS, GridPos { x: 1, y: 1 }).expect("空地可放置");
    assert!(w.pending_placement.is_empty(), "放置消除未放置条目");
    let e = &w.entities[&id];
    assert_eq!(e.hp, 800, "放置即完成、满血");
    assert_eq!(e.deploy, None, "普通建筑 deploy: None");
    assert_eq!(e.miner, None);

    // 无条目再放置 → 拒绝。
    assert_eq!(
        apply_place(&mut w, &m, &r, 0, BARRACKS, GridPos { x: 1, y: 1 }),
        Err(CmdError::NoPendingPlacement { player: 0, item: BARRACKS })
    );
}

// ===========================================================================
// 决议 ③：单位完成 → 创建 Entity（miner 不变量 + 出兵点 + id 分配）
// ===========================================================================

#[test]
fn test_unit_completion_spawns_entity_with_miner_invariant() {
    let r = rules();
    // 席位 0 锚点实体（兵营 @ (2, 3)）：出兵点 = 席位最小 EntityId 实体锚点格。
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 2, 3)]);
    apply_enqueue(&mut w, &r, 0, MINER).expect("资金足够"); // cost 1400 → 1400 tick
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够"); // cost 200 → 之后 200 tick

    for _ in 0..1_600 {
        tick_production(&mut w, &r, &full_power());
    }

    // 单位完成不进 pending_placement。
    assert!(w.pending_placement.is_empty(), "单位完成不进 pending_placement");
    assert!(w.players[&0].queue.is_empty());

    // 矿车：`miner: Some`（mine_ore 有值 → `initial_miner_state` 建不变量）。
    let miner_e = w.entities.get(&2).expect("矿车出兵生成实体");
    assert_eq!(miner_e.owner, 0);
    assert_eq!(miner_e.kind, MINER);
    assert_eq!(miner_e.hp, 600, "满血出厂");
    assert_eq!(miner_e.deploy, None);
    assert_eq!(
        miner_e.miner.as_ref().map(|s| s.phase),
        Some(MinerPhase::Idle),
        "矿车态由 initial_miner_state 建立"
    );
    assert_eq!(miner_e.pos_x, Fixed(2 * COORD_SCALE), "出兵点 = 席位最小 EntityId 实体锚点格");
    assert_eq!(miner_e.pos_y, Fixed(3 * COORD_SCALE));

    // 步兵：`miner: None`（无 mine_ore）。不变量两向钉死。
    let inf_e = w.entities.get(&3).expect("步兵出兵生成实体");
    assert_eq!(inf_e.miner, None);
    for (e, item) in [(miner_e, MINER), (inf_e, INFANTRY)] {
        assert_eq!(
            e.miner.is_some(),
            r.items[&item].mine_ore.is_some(),
            "不变量：miner Some ⟺ 条目 mine_ore 有值"
        );
    }

    // id 分配水位只前进（防 id 复用 ABA）。
    assert_eq!(w.next_entity_id, 4, "两次出兵取 2/3，水位前进到 4");
}

// ===========================================================================
// 决议 ②：队列结构钉死（席位单队列共享）+ 入队校验口径
// ===========================================================================

#[test]
fn test_enqueue_deducts_cost_shared_single_queue_and_validation() {
    let r = rules();
    let mut w = world(1_000, vec![]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够"); // −200
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("资金足够"); // −600

    assert_eq!(w.players[&0].funds, 200, "入队一次性扣全款");
    // 兵营/车厂/建造厂共享**席位单队列**（FIFO；逐 tick 只推进队首一条）。
    assert_eq!(
        w.players[&0].queue.iter().map(|e| e.item).collect::<Vec<_>>(),
        vec![INFANTRY, POWER_PLANT],
        "按席位单队列（共享）"
    );
    assert_eq!(w.players[&0].queue[0], QueueEntry { item: INFANTRY, progress: 0, total: 200_000 });

    // 校验口径：Err 路径绝不动世界。
    let funds_before = w.players[&0].funds;
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, MCV),
        Err(CmdError::NotProducible { item: MCV }),
        "建造手段类禁产（第一版禁第二基地）"
    );
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, REFINERY),
        Err(CmdError::InsufficientFunds { player: 0 }),
        "资金不足拒绝"
    );
    assert_eq!(apply_enqueue(&mut w, &r, 0, 99), Err(CmdError::UnknownItem { item: 99 }));
    assert_eq!(apply_enqueue(&mut w, &r, 7, INFANTRY), Err(CmdError::NoSuchPlayer { player: 7 }));
    assert_eq!(w.players[&0].funds, funds_before, "Err 路径绝不动世界");
    assert_eq!(w.players[&0].queue.len(), 2);
}

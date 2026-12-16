//! 规约 M1 production 1 + M1-INT 2 + 补充断言：生产队列与建筑被毁退款（Task 12）
//! + 预审修正（队列按「席位 × 类别」键控 + 显式类别字段）。
//!
//! 用例（规约「production.rs 生产队列」+ 决议 ⑥ 补充 + 预审修正 ①②）：
//! 1. `test_production_building_destroyed_cancels_only_its_category_queue`
//!    （规约 M1 production 1，修正口径改写）：被毁处置按被毁实体条目 `produces`
//!    取消**该类别**队列并按剩余进度比例退款——**杀电厂（无 `produces`）不取消
//!    造到 90% 的坦克队列**、杀兵营取消步兵队列并退款（trunc 精确 50）、杀车厂
//!    取消坦克队列并退款（trunc 精确 699）；席位隔离；单位被毁不触碰任何队列。
//! 2. `test_production_category_discrimination_not_footprint_heuristic`
//!    （修正 ① 类别判别真差分）：2×2 单位 / 1×1 建筑各自走对分支（证伪
//!    footprint > 1×1 启发式）；被毁判别同样按 `produces` 而非占地。
//! 3. `test_production_queue_honor_low_power_penalty_with_floor`（规约 M1-INT 2）：
//!    断电 → 队列进度按非零下限减速但不停；电厂生产可以完成；完成未放置不计
//!    电力（结算不追补）；放置即完成、**下一 tick 电力恢复**。
//! 4. `test_production_queue_speed_modulated_by_power`（决议 ⑥ 补充）：同一条目
//!    两种 power（充足 1000‰ vs 低电 250‰）队列推进速度按 `production_speed_permille`
//!    调制（精确比例 4:1）。
//! 5. `test_completed_building_pending_placement_not_build_means`（决议 ⑥ 补充）：
//!    建筑完成只进 `pending_placement`（完成未放置），**不生成实体**——
//!    「不是建造手段、不否决 rout」的数据结构层面口径；放置即完成（满血、
//!    `deploy: None`）；`apply_place` 错误路径（放不下保留条目 / 无条目）。
//! 6. `test_unit_completion_spawns_entity_with_miner_invariant`（决议 ③）：
//!    单位完成 → 创建 `Entity`（出兵点 = 席位最小 `EntityId` 实体锚点格），
//!    `miner: Some ⟺ mine_ore` 不变量由 `initial_miner_state` 建立；类别队列
//!    并行推进（步兵 200 tick 先出兵、矿车 1400 tick）。
//! 7. `test_enqueue_deducts_cost_per_category_queue_and_validation`（决议 ②
//!    改写钉死队列结构）：入队一次性扣全款；队列按**「席位 × 类别」键控**
//!    （步兵/建筑各一条侧栏队列）；同类别 FIFO 排队；建造手段类禁产 /
//!    未知条目 / 未知席位 / 队列满一律 `Err` 且绝不动世界；欠款也可入队（按进度付款）。
//! 8. `test_ruleset_hash_includes_category_and_produces`（修正 ⑤）：
//!    `category`/`produces` 参与 `ruleset_hash`——扰动差分 + 三类别两两不同哈希。
//!
//! 夹具口径：真数据表 `data/factions/first.toml`（测试即校验数据文件可加载）；
//! 进度单位 = ‰资金（`total = cost × 1000`），全速 1 tick 推进 1000‰ = 1 资金当量。
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`/`VecDeque`，时间只用逻辑 tick。

use std::collections::BTreeMap;

use engine::{
    apply_enqueue, apply_place, complete_construction, on_building_destroyed,
    production_speed_permille, settle_power, tick_production, CmdError, DeployState, Entity,
    EntityId, Fixed, GridPos, ItemCategory, ItemId, MapData, MapState, MinerPhase, MoveIntegrator,
    PlayerId, PlayerState, PowerState, QueueEntry, RngState, Ruleset, WorldState, COORD_SCALE,
    POWER_SUFFICIENT_PERMILLE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;
const MINER: ItemId = 5;
const BARRACKS: ItemId = 6;
const WAR_FACTORY: ItemId = 7;
const INFANTRY: ItemId = 8;
const VEHICLE: ItemId = 9;
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;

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
        ore_regen_per_tick: 0,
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
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy: None,
        miner: None,
    }
}

/// 建造厂（完成）实体：生产前置（Building 类别）要求的「已完成生产建筑」。
/// `deploy` 初值口径 = [`engine::initial_deploy_state`]（Conyard 类 → 完成态）。
fn conyard_ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64) -> Entity {
    let mut e = ent(id, owner, kind, gx, gy);
    e.deploy = Some(DeployState::BuildingComplete { from_item: kind });
    e
}

/// 世界：席位 0（资金显式）+ 实体表。
fn world(funds: i64, entities: Vec<Entity>) -> WorldState {
    let mut players = BTreeMap::new();
    players.insert(0, PlayerState { funds });
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    WorldState {
        tick: 0,
        rng: RngState(0),
        players,
        queues: BTreeMap::new(),
        entities: ents,
        map: MapState::new(0, 0, Vec::new(), BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

/// 该（席位, 类别）队列条目快照（不变量「键存在 ⟺ 队列非空」→ 缺键 = 空队列）。
fn q(w: &WorldState, player: PlayerId, cat: ItemCategory) -> Vec<QueueEntry> {
    w.queues.get(&(player, cat)).map(|d| d.iter().copied().collect()).unwrap_or_default()
}

/// 充足档电力（单席位）。
fn full_power() -> BTreeMap<PlayerId, PowerState> {
    BTreeMap::from([(0, PowerState { supply: 100, demand: 0 })])
}

// ===========================================================================
// 主生产建筑（双击指定）：新单位从主厂出兵
// ===========================================================================

/// 两栋兵营时，指定第二栋为主厂 → 新兵出现在第二栋旁（不是最早那栋）。
#[test]
fn test_primary_producer_directs_spawn_location() {
    use engine::apply_set_primary;

    let r = rules();
    // 兵营 1 在 (0,0)，兵营 2 在 (20,0)（都能放 2×2）。
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 0, BARRACKS, 20, 0)]);
    apply_set_primary(&mut w, &r, 0, 2);
    assert_eq!(w.primary_producer.get(&(0, ItemCategory::Infantry)), Some(&2));

    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("有兵营应可入队");
    // 步兵 cost=200 → 全速 4× 速率：50 tick 完成；多跑几 tick 保证出兵。
    for _ in 0..60 {
        tick_production(&mut w, &r, &full_power());
    }
    // 找新生成的步兵实体（id 不是 1/2），检查离主厂更近。
    let inf = w
        .entities
        .values()
        .find(|e| e.kind == INFANTRY && e.owner == 0)
        .expect("步兵应已出兵");
    let gx = inf.pos_x.0.div_euclid(COORD_SCALE);
    assert!(gx >= 15, "新兵应在主厂（x=20）旁，而不是旧厂（x=0）：实际 x={gx}");

    // 主厂被卖/被毁 → 登记清理，回退到最小 id。
    on_building_destroyed(&mut w, 2, &r);
    w.entities.remove(&2);
    assert_eq!(w.primary_producer.get(&(0, ItemCategory::Infantry)), None, "主厂失效后清登记");
}

// ===========================================================================
// 建筑维修 / 出售
// ===========================================================================

/// 维修：每 tick 恢复 max/200 HP 并扣 `cost × heal / max`；断钱暂停；满血自动结束。
/// 出售：立即移除并退 `cost × hp/max / 2`；他人建筑/非建筑一律拒绝。
#[test]
fn test_building_repair_and_sell() {
    use engine::{apply_repair, apply_sell, tick_repairs};

    let r = rules();
    let mut w = world(
        10_000,
        vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 1, BARRACKS, 4, 0)],
    );
    // 兵营 hp = 800；打到 100。
    w.entities.get_mut(&1).unwrap().hp = 100;

    apply_repair(&mut w, &r, 0, 1, true).expect("己方建筑可维修");
    assert!(w.entities[&1].repairing, "进入维修状态");

    // 1 tick：heal = 800/200 = 4；pay = 500×4/800 = 2。
    let f0 = w.players[&0].funds;
    tick_repairs(&mut w, &r);
    assert_eq!(w.entities[&1].hp, 104, "每 tick 修复 max/200");
    assert_eq!(w.players[&0].funds, f0 - 2, "按修复量扣款");

    // 资金不足 → 暂停（不修不扣）。
    w.players.get_mut(&0).unwrap().funds = 0;
    tick_repairs(&mut w, &r);
    assert_eq!(w.entities[&1].hp, 104, "断钱暂停维修");

    // 有钱后继续，直到满血自动结束。
    w.players.get_mut(&0).unwrap().funds = 100_000;
    for _ in 0..400 {
        tick_repairs(&mut w, &r);
    }
    assert_eq!(w.entities[&1].hp, 800, "修满");
    assert!(!w.entities[&1].repairing, "满血自动结束维修");

    // 他人建筑 / 非建筑：拒绝。
    assert!(apply_repair(&mut w, &r, 0, 2, true).is_err(), "不能维修他人建筑");
    assert!(apply_sell(&mut w, &r, 0, 2).is_err(), "不能出售他人建筑");
    w.entities.insert(9, ent(9, 0, INFANTRY, 6, 0));
    assert!(apply_sell(&mut w, &r, 0, 9).is_err(), "单位不可出售");

    // 出售满血兵营：500 × 800/800 / 2 = 250。
    let f = w.players[&0].funds;
    apply_sell(&mut w, &r, 0, 1).expect("己方建筑可出售");
    assert!(!w.entities.contains_key(&1), "出售即移除实体");
    assert_eq!(w.players[&0].funds, f + 250, "退款 = 50% 折价");

    // 折价按当前血量：半血兵营只退 125。
    let mut w2 = world(0, vec![ent(3, 0, BARRACKS, 0, 0)]);
    w2.entities.get_mut(&3).unwrap().hp = 400;
    apply_sell(&mut w2, &r, 0, 3).expect("可出售");
    assert_eq!(w2.players[&0].funds, 125, "半血 = 50% × 50%");
}

/// 出售建筑时：移动中还击（`auto_attack`）的单位只清攻击目标、保留移动指令；
/// 显式追击（非 auto）的单位仍按原口径清掉追击 `move_target`。
#[test]
fn test_sell_building_keeps_moving_auto_target_move_order() {
    use engine::apply_sell;

    let r = rules();
    let mut w = world(
        0,
        vec![
            ent(1, 0, BARRACKS, 0, 0),
            ent(2, 1, VEHICLE, 4, 0),
            ent(3, 1, VEHICLE, 5, 0),
        ],
    );
    // 单位 2：移动中自动索敌建筑 1（auto_attack = true）。
    {
        let u = w.entities.get_mut(&2).unwrap();
        u.move_target = Some(GridPos { x: 7, y: 0 });
        u.move_int.path_param = 3;
        u.attack_target = Some(1);
        u.auto_attack = true;
    }
    // 单位 3：显式攻击建筑 1（追击），auto_attack = false。
    {
        let u = w.entities.get_mut(&3).unwrap();
        u.move_target = Some(GridPos { x: 1, y: 0 });
        u.move_int.path_param = 5;
        u.attack_target = Some(1);
    }
    apply_sell(&mut w, &r, 0, 1).expect("己方建筑可出售");
    assert!(!w.entities.contains_key(&1), "出售即移除实体");
    let auto = &w.entities[&2];
    assert_eq!(auto.attack_target, None, "出售清攻击目标");
    assert!(!auto.auto_attack, "清自动目标标记");
    assert_eq!(
        auto.move_target,
        Some(GridPos { x: 7, y: 0 }),
        "移动中还击保留移动指令"
    );
    assert_eq!(auto.move_int.path_param, 3, "保留路径进度");
    let explicit = &w.entities[&3];
    assert_eq!(explicit.attack_target, None);
    assert_eq!(explicit.move_target, None, "显式追击仍清追击移动目标");
}

// ===========================================================================
// 多生产建筑加速（RA2 手感）：同类别每多一栋已完成的生产建筑 +50%，封顶 4×
// ===========================================================================

/// 多生产建筑加速：每多一栋已完成的生产建筑 +50%，封顶 4×（7 栋）；
/// 在建的不计；低电地板同倍率放大。
#[test]
fn test_extra_producers_speed_up_production() {
    let r = rules();
    let mut w = world(100_000, vec![ent(1, 0, BARRACKS, 0, 0)]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("有兵营应可入队");

    // n 栋 → 每 tick 推进量（‰，含全局 4×）：1 栋 4000、2 栋 6000、3 栋 8000、
    // 4 栋 10000、5 栋 12000、6 栋 14000、7 栋 16000（封顶）、8 栋仍 16000。
    // 先推进一 tick 建立基准（1 栋 = 4000‰/tick）。
    tick_production(&mut w, &r, &full_power());
    let mut prev = q(&w, 0, ItemCategory::Infantry)[0].progress;
    for (n, want) in [
        (2u64, 6_000u64),
        (3, 8_000),
        (4, 10_000),
        (5, 12_000),
        (6, 14_000),
        (7, 16_000),
        (8, 16_000),
    ] {
        while (w
            .entities
            .values()
            .filter(|e| e.kind == BARRACKS && e.owner == 0)
            .count() as u64)
            < n
        {
            let id = w.entities.keys().next_back().copied().unwrap_or(0) + 2;
            let k = id as i64;
            w.entities.insert(id, ent(id, 0, BARRACKS, (k * 3) % 40, (k * 5) % 40));
        }
        tick_production(&mut w, &r, &full_power());
        let now = q(&w, 0, ItemCategory::Infantry)[0].progress;
        assert_eq!(now - prev, want, "{n} 栋兵营 → 每 tick 推进 {want}‰");
        prev = now;
    }

    // 在建的不算：把 6 栋改成「在建」→ 只剩 2 栋有效 → 1.5×。
    let ids: Vec<u64> = w
        .entities
        .values()
        .filter(|e| e.kind == BARRACKS && e.owner == 0)
        .map(|e| e.id)
        .collect();
    for id in ids.iter().skip(2) {
        let e = w.entities.get_mut(id).expect("兵营存在");
        e.deploy = Some(engine::DeployState::BuildingUnderConstruction {
            progress: 1,
            from_item: 1,
            orig: GridPos { x: 0, y: 0 },
        });
    }
    tick_production(&mut w, &r, &full_power());
    let now = q(&w, 0, ItemCategory::Infantry)[0].progress;
    assert_eq!(now - prev, 6_000, "在建不计：2 栋有效 → 1.5× × 全局 4×");

    // 低电地板（250‰）也按倍率放大：250 × 1500 / 1000 = 375 → 再乘全局 4× = 1500。
    let low = BTreeMap::from([(0, PowerState { supply: 0, demand: 100 })]);
    let mut w2 = world(
        10_000,
        vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 0, BARRACKS, 4, 0)],
    );
    apply_enqueue(&mut w2, &r, 0, INFANTRY).expect("有兵营应可入队");
    tick_production(&mut w2, &r, &low);
    assert_eq!(
        q(&w2, 0, ItemCategory::Infantry)[0].progress,
        1_500,
        "低电地板 250‰ × 1.5 × 全局 4× = 1500‰"
    );
}

// ===========================================================================
// 规约 M1 production 1（修正口径）：被毁处置按 produces 取消该类别队列 + 退款
// ===========================================================================

#[test]
fn test_production_building_destroyed_cancels_only_its_category_queue() {
    let r = rules();
    let mut w = world(
        10_000,
        vec![
            ent(1, 0, BARRACKS, 0, 0),
            ent(2, 0, WAR_FACTORY, 4, 0),
            ent(3, 0, POWER_PLANT, 0, 4),
            ent(7, 1, BARRACKS, 0, 8),
            ent(8, 1, WAR_FACTORY, 4, 8),
        ],
    );
    w.players.insert(1, PlayerState { funds: 5_000 });

    // **渐进扣款**：入队只校验可负担，不当场扣钱。
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够");
    apply_enqueue(&mut w, &r, 0, VEHICLE).expect("资金足够");
    apply_enqueue(&mut w, &r, 1, INFANTRY).expect("资金足够");
    assert_eq!(w.players[&0].funds, 10_000, "入队不扣款（随进度扣）");

    // 推进 25 tick（全局 4× → 4000‰/tick）：进度 100_000；已付 = cost × 100_000 / total。
    // 步兵：200 × 100_000 / 200_000 = 100；载具：700 × 100_000 / 700_000 = 100。
    for _ in 0..25 {
        tick_production(&mut w, &r, &full_power());
    }
    assert_eq!(
        q(&w, 0, ItemCategory::Infantry),
        vec![QueueEntry { item: INFANTRY, progress: 100_000, total: 200_000, paid: 100 }]
    );
    assert_eq!(
        q(&w, 0, ItemCategory::Vehicle),
        vec![QueueEntry { item: VEHICLE, progress: 100_000, total: 700_000, paid: 100 }]
    );
    assert_eq!(w.players[&0].funds, 10_000 - 100 - 100, "按进度累计扣款");

    // 杀电厂（无 produces）→ 不取消任何队列、不退款。
    on_building_destroyed(&mut w, 3, &r);
    assert_eq!(q(&w, 0, ItemCategory::Infantry).len(), 1, "杀电厂不取消步兵队列");
    assert_eq!(q(&w, 0, ItemCategory::Vehicle).len(), 1, "杀电厂不取消坦克队列");
    assert_eq!(w.players[&0].funds, 10_000 - 200, "无 produces 被毁实体不退款");

    // 杀兵营 → 取消步兵队列，退「已付」100。
    on_building_destroyed(&mut w, 1, &r);
    assert!(q(&w, 0, ItemCategory::Infantry).is_empty(), "杀兵营取消步兵队列");
    assert!(!w.queues.contains_key(&(0, ItemCategory::Infantry)), "空队列移除键");
    assert_eq!(w.players[&0].funds, 10_000 - 200 + 100, "退款 = 已付金额");

    // 杀车厂 → 取消坦克队列，退已付 100。
    on_building_destroyed(&mut w, 2, &r);
    assert!(q(&w, 0, ItemCategory::Vehicle).is_empty(), "杀车厂取消坦克队列");
    assert_eq!(w.players[&0].funds, 10_000, "两笔退款后回到原额");

    // 席位隔离：席位 1 未受影响（其条目仍在、资金未被扣/退）。
    assert_eq!(q(&w, 1, ItemCategory::Infantry).len(), 1, "席位 1 队列不受影响");
    // 席位 1 同被打表推进 25 tick：渐进扣款已付 100（不被席位 0 的退款波及）。
    assert_eq!(w.players[&1].funds, 5_000 - 100, "席位 1 只受自己生产扣款影响");

    // 单位被毁不触碰任何队列。
    apply_enqueue(&mut w, &r, 1, VEHICLE).expect("资金足够");
    w.entities.insert(4, ent(4, 1, INFANTRY, 1, 1));
    on_building_destroyed(&mut w, 4, &r);
    assert_eq!(q(&w, 1, ItemCategory::Infantry).len(), 1, "单位被毁不取消生产队列");
}

// ===========================================================================
// E4（审查 B14）：同类生产建筑尚存时，被毁/出售不清空整条队列
// ===========================================================================

/// 两座兵营：打掉一座队列与资金不变；打掉最后一座才取消并退款。
#[test]
fn test_destroying_one_of_two_barracks_keeps_queue() {
    let r = rules();
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 0, BARRACKS, 4, 0), ent(3, 0, POWER_PLANT, 0, 4)]);
    for _ in 0..3 {
        apply_enqueue(&mut w, &r, 0, INFANTRY).unwrap();
    }
    for _ in 0..10 {
        tick_production(&mut w, &r, &full_power());
    }
    let funds = w.players[&0].funds;
    let before = q(&w, 0, ItemCategory::Infantry);
    assert_eq!(before.len(), 3);
    assert!(before[0].paid > 0, "首个已付一部分");
    on_building_destroyed(&mut w, 1, &r);
    w.entities.remove(&1); // 钩子契约：调用方随后移除实体
    assert_eq!(q(&w, 0, ItemCategory::Infantry), before, "仍有兵营：队列原样保留");
    assert_eq!(w.players[&0].funds, funds, "不退款");
    on_building_destroyed(&mut w, 2, &r);
    assert!(q(&w, 0, ItemCategory::Infantry).is_empty(), "最后一座兵营被毁：取消");
    assert!(w.players[&0].funds > funds, "退已付");
}

/// 主生产建筑被毁：清登记回退最小 id，队列保留，后续出兵仍在兵营 1 旁。
#[test]
fn test_destroyed_primary_producer_falls_back() {
    use engine::apply_set_primary;
    let r = rules();
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 0, BARRACKS, 20, 0)]);
    apply_set_primary(&mut w, &r, 0, 2);
    assert_eq!(w.primary_producer.get(&(0, ItemCategory::Infantry)), Some(&2));
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("有兵营应可入队");
    for _ in 0..5 {
        tick_production(&mut w, &r, &full_power());
    }
    let before = q(&w, 0, ItemCategory::Infantry);
    on_building_destroyed(&mut w, 2, &r);
    w.entities.remove(&2);
    assert_ne!(w.primary_producer.get(&(0, ItemCategory::Infantry)), Some(&2), "清掉失效主厂登记");
    assert_eq!(q(&w, 0, ItemCategory::Infantry), before, "队列保留");
    for _ in 0..60 {
        tick_production(&mut w, &r, &full_power());
    }
    let inf = w.entities.values().find(|e| e.kind == INFANTRY && e.owner == 0).expect("步兵已出兵");
    let gx = inf.pos_x.0.div_euclid(COORD_SCALE);
    assert!(gx < 10, "主厂失效后回退最小 id 兵营 1 旁出兵（实际 x={gx}）");
}

/// 两座车厂：卖一座，载具队列保留。
#[test]
fn test_selling_one_of_two_factories_keeps_queue() {
    use engine::apply_sell;
    let r = rules();
    let mut w = world(10_000, vec![ent(1, 0, WAR_FACTORY, 0, 0), ent(2, 0, WAR_FACTORY, 8, 0)]);
    apply_enqueue(&mut w, &r, 0, VEHICLE).expect("有车厂应可入队");
    for _ in 0..10 {
        tick_production(&mut w, &r, &full_power());
    }
    let before = q(&w, 0, ItemCategory::Vehicle);
    assert_eq!(before.len(), 1);
    assert!(before[0].paid > 0);
    apply_sell(&mut w, &r, 0, 1).expect("己方车厂可出售");
    assert!(!w.entities.contains_key(&1), "出售即移除");
    assert_eq!(q(&w, 0, ItemCategory::Vehicle), before, "仍有车厂：载具队列保留");
}

// ===========================================================================
// E5（审查 B11 引擎侧，Q2 已批准）：待放置建筑占建筑槽、可取消并全额退款
// ===========================================================================

/// 建筑单槽：有本席位待放置条目时再 Build 返回 QueueBusy，资金/队列不变。
#[test]
fn test_building_slot_busy_while_pending_placement() {
    let r = rules();
    let mut w = world(10_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    w.pending_placement.push((0, POWER_PLANT));
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, POWER_PLANT),
        Err(CmdError::QueueBusy { player: 0, item: POWER_PLANT })
    );
    assert_eq!(w.players[&0].funds, 10_000, "拒绝不动资金");
    assert!(w.queues.is_empty(), "拒绝不入队");
}

/// 取消待放置建筑：移除最早一条并按 cost 全额退款。
#[test]
fn test_cancel_pending_placement_refunds_full_cost() {
    use engine::economy::production::apply_cancel_production;
    let r = rules();
    let mut w = world(1_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    w.pending_placement.push((0, POWER_PLANT));
    apply_cancel_production(&mut w, &r, 0, ItemCategory::Building).expect("可取消待放置");
    assert!(w.pending_placement.is_empty(), "待放置条目移除");
    assert_eq!(w.players[&0].funds, 1_000 + 600, "全额退款 power_plant cost=600");
}

/// 取消待放置只影响本席位，且移除的是本席位最早一条。
#[test]
fn test_cancel_pending_only_affects_own_seat() {
    use engine::economy::production::apply_cancel_production;
    let r = rules();
    let mut w = world(1_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    w.players.insert(1, PlayerState { funds: 5_000 });
    w.pending_placement = vec![(1, POWER_PLANT), (0, BARRACKS)];
    apply_cancel_production(&mut w, &r, 0, ItemCategory::Building).expect("可取消");
    assert_eq!(w.pending_placement, vec![(1, POWER_PLANT)], "只移除席位 0 的条目");
    assert_eq!(w.players[&1].funds, 5_000, "他席位资金不变");
    assert_eq!(w.players[&0].funds, 1_000 + 500, "本位退 barracks cost=500");
}

/// 无队列无待放置 → 原错误 QueueEmpty。
#[test]
fn test_cancel_building_with_empty_queue_and_no_pending_is_error() {
    use engine::economy::production::apply_cancel_production;
    let r = rules();
    let mut w = world(1_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    assert_eq!(
        apply_cancel_production(&mut w, &r, 0, ItemCategory::Building),
        Err(CmdError::QueueEmpty { player: 0 })
    );
}

/// 待放置建筑不挡单位队列。
#[test]
fn test_unit_queue_not_blocked_by_pending_building() {
    let r = rules();
    let mut w = world(10_000, vec![conyard_ent(1, 0, CONYARD, 4, 4), ent(2, 0, BARRACKS, 0, 0)]);
    w.pending_placement.push((0, POWER_PLANT));
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("单位队列不受待放置影响");
    assert_eq!(q(&w, 0, ItemCategory::Infantry).len(), 1);
}

/// 完整链路：电厂入队 → 完成进入待放置（已扣 600）→ 取消回到初值。
#[test]
fn test_full_flow_build_complete_cancel() {
    use engine::economy::production::apply_cancel_production;
    let r = rules();
    let mut w = world(10_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("电厂入队");
    for _ in 0..200 {
        if !w.pending_placement.is_empty() {
            break;
        }
        tick_production(&mut w, &r, &full_power());
    }
    assert_eq!(w.pending_placement, vec![(0, POWER_PLANT)], "进入待放置");
    assert_eq!(w.players[&0].funds, 10_000 - 600, "完成时已扣 600");
    apply_cancel_production(&mut w, &r, 0, ItemCategory::Building).expect("取消待放置");
    assert!(w.pending_placement.is_empty());
    assert_eq!(w.players[&0].funds, 10_000, "全额退回初值");
    assert!(w.queues.is_empty());
}

#[test]
fn test_category_discrimination_not_footprint_heuristic() {
    // 真差分夹具：2×2 单位与 1×1 建筑/1×1 生产建筑——footprint 启发式必错，
    // 显式 category/produces 必对。
    const DIFF_TOML: &str = r#"
build_radius = 8
max_queue_per_category = 100
production_rate_permille = 4000
[[items]]
id = 1
name = "big_vehicle"
footprint = [2, 2]
hp = 300
cost = 7
power = 0
category = "vehicle"
build_time = 1
speed = 1

[[items]]
id = 2
name = "tiny_building"
speed = 1
footprint = [1, 1]
hp = 100
cost = 5
power = 0
category = "building"
build_time = 1

[[items]]
id = 3
name = "tiny_factory"
speed = 1
footprint = [1, 1]
hp = 100
cost = 5
power = 0
category = "building"
produces = "vehicle"
build_time = 1

[[items]]
id = 4
name = "tiny_unit"
speed = 1
footprint = [1, 1]
hp = 50
cost = 2
power = 0
category = "vehicle"
build_time = 1

[[items]]
id = 5
name = "tiny_conyard"
speed = 1
footprint = [2, 2]
hp = 100
cost = 5
power = 0
category = "building"
produces = "building"
is_conyard = true
build_time = 5
"#;
    let r = Ruleset::from_toml(DIFF_TOML).expect("差分夹具应加载");
    // 夹具生产建筑：tiny_conyard（Building 前置）+ tiny_factory（Vehicle 前置）。
    let mut w = world(100, vec![conyard_ent(7, 0, 5, 0, 0), ent(8, 0, 3, 4, 0)]);

    // 2×2 单位 → 创建实体（footprint 启发式会误进 pending_placement）。
    apply_enqueue(&mut w, &r, 0, 1).expect("资金足够"); // −7
    for _ in 0..7 {
        tick_production(&mut w, &r, &full_power());
    }
    assert!(w.pending_placement.is_empty(), "2×2 单位不得进 pending_placement（启发式证伪）");
    assert_eq!(w.entities.get(&9).expect("2×2 单位完成出兵生成实体").kind, 1);

    // 1×1 建筑 → 完成未放置（启发式会误生成实体）。
    apply_enqueue(&mut w, &r, 0, 2).expect("资金足够"); // −5
    for _ in 0..5 {
        tick_production(&mut w, &r, &full_power());
    }
    assert_eq!(w.pending_placement, vec![(0, 2)], "1×1 建筑进 pending_placement（启发式证伪）");
    assert_eq!(w.entities.len(), 3, "1×1 建筑完成不得生成实体（夹具 2 + 单位 1）");

    // 被毁判别同样按 produces 而非 footprint：2×2 单位被毁不碰队列、
    // 1×1 生产建筑（produces = Vehicle）被毁取消载具队列并退款。
    apply_enqueue(&mut w, &r, 0, 1).expect("资金足够"); // −7，载具队列 total 7_000
    {
        let e = &mut w.queues.get_mut(&(0, ItemCategory::Vehicle)).unwrap()[0];
        e.progress = 3_500; // 50%
        e.paid = 3; // 渐进扣款口径下已付 7×3500/7000 = 3（trunc）
    }
    w.entities.insert(5, ent(5, 0, 1, 0, 0)); // 2×2 单位实体
    on_building_destroyed(&mut w, 5, &r);
    assert_eq!(q(&w, 0, ItemCategory::Vehicle).len(), 1, "2×2 单位被毁不得取消队列（启发式证伪）");
    w.entities.insert(6, ent(6, 0, 3, 4, 4)); // 1×1 生产建筑实体
    on_building_destroyed(&mut w, 6, &r);
    w.entities.remove(&6); // 钩子契约：调用方随后移除实体
    // E4：夹具里还有另一座 vehicle 生产建筑（id 8）→ 打掉 6 队列保留；
    // 打掉最后一座（8）才取消其类别队列。
    assert_eq!(q(&w, 0, ItemCategory::Vehicle).len(), 1, "仍有同类生产建筑：队列保留");
    on_building_destroyed(&mut w, 8, &r);
    assert!(q(&w, 0, ItemCategory::Vehicle).is_empty(), "最后一座 1×1 生产建筑被毁取消其类别队列");
    // 渐进扣款：退「已付」3（= 7 × 3_500 / 7_000 trunc）。
    // 资金轨迹：100 −(7 tick 付 7) −(5 tick 付 5) −(入队不扣) + 退 3 = 91。
    assert_eq!(w.players[&0].funds, 91, "退款 = 已付金额");
}

// ===========================================================================
// 规约 M1-INT 2：断电减速但不停；电厂生产可以完成；建成下一 tick 电力恢复
// ===========================================================================

#[test]
fn test_production_queue_honor_low_power_penalty_with_floor() {
    let r = rules();
    let m = map_data();
    // 断电场景：只有精炼（−50 耗电）无电厂 → 供给 0、需求 50。
    // 建造厂（完成）夹具：生产前置（Building 类别）要求；其条目 power = 0 不影响断电口径。
    let mut w = world(1_000, vec![ent(1, 0, REFINERY, 0, 0), conyard_ent(2, 0, CONYARD, 6, 0)]);
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("资金足够"); // −600，进建筑队列

    // 低电调制：减速到非零下限 250‰（1/4 速），再乘全局速率 4× = 1000‰/tick。
    let power = settle_power(&mut w, &r);
    assert_eq!(production_speed_permille(&power[&0], &r), 250, "断电降档到下限 250‰");
    tick_production(&mut w, &r, &power);
    assert_eq!(q(&w, 0, ItemCategory::Building)[0].progress, 1_000, "断电按下限推进（250‰×4），不停");

    // 电厂生产可以完成：total 600_000 / 1000‰ = 600 tick（首 tick 已推进一次）。
    for _ in 1..600 {
        let power = settle_power(&mut w, &r);
        tick_production(&mut w, &r, &power);
    }
    assert!(q(&w, 0, ItemCategory::Building).is_empty(), "电厂生产可以完成（下限非零）");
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
    // 夹具兵营（两席位各自的 Infantry 生产前置）；power 断言走手造 power 表，
    // 与夹具条目电力无关。
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0), ent(2, 1, BARRACKS, 4, 0)]);
    w.players.insert(1, PlayerState { funds: 10_000 });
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
    assert_eq!(q(&w, 0, ItemCategory::Infantry)[0].progress, 40_000, "充足档 4000‰/tick（全局 4×）");
    assert_eq!(q(&w, 1, ItemCategory::Infantry)[0].progress, 10_000, "低电档 1000‰/tick（250‰×4）");
    // 按席位调制互不影响：同一类别队列结构、两种速度精确 4:1。
    assert_eq!(
        q(&w, 0, ItemCategory::Infantry)[0].progress,
        q(&w, 1, ItemCategory::Infantry)[0].progress * 4,
        "队列推进速度 = production_speed_permille（按席位取 power）"
    );
}

// ===========================================================================
// 决议 ⑥ 补充：建筑完成进 pending_placement（不否决 rout 的数据面）+ 放置
// ===========================================================================

/// 建造范围：新建筑必须落在**己方已有建筑**足迹 8 格（Chebyshev）内；
/// 敌建筑不扩范围；范围随新建建筑向外扩展（链式扩建）。
#[test]
fn test_place_building_requires_own_building_within_radius() {
    use engine::map::{in_build_radius, BUILD_RADIUS};
    use engine::PlaceError;

    let r = rules();
    // 48×48 全可走/可建图：确保「远」是范围问题而不是越界。
    let m = MapData {
        w: 48,
        h: 48,
        walk: vec![1; 48 * 48],
        build: vec![1; 48 * 48],
        ore: vec![0; 48 * 48],
        ore_regen_per_tick: 0,
        initial: Vec::new(),
    };
    let mut w = world(10_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    w.pending_placement.push((0, BARRACKS));

    // 远在 (40,40)：地形合法但超出建造范围 → 拒绝且保留待放置。
    let far = GridPos { x: 40, y: 40 };
    assert!(!in_build_radius(&w, &r, 0, BARRACKS, far), "40 格外不应可建");
    let err = apply_place(&mut w, &m, &r, 0, BARRACKS, far).unwrap_err();
    assert!(
        matches!(err, engine::CmdError::Placement(PlaceError::TooFarFromBase { .. })),
        "超范围应报 TooFarFromBase：{err:?}"
    );
    assert_eq!(w.pending_placement, vec![(0, BARRACKS)], "失败保留待放置");

    // 近处 (8,4)：在范围内 → 成功。
    let near = GridPos { x: 8, y: 4 };
    assert!(in_build_radius(&w, &r, 0, BARRACKS, near), "近处应可建");
    apply_place(&mut w, &m, &r, 0, BARRACKS, near).expect("范围内应可放置");

    // 新建筑向外扩展范围：以新兵营（8..=9）为锚，(16,4) 距它 7 格，可建；
    // 但从建造厂（4..=6）看是 10 格，已超出 8 格。
    let chained = GridPos { x: 16, y: 4 };
    assert_eq!(BUILD_RADIUS, 8, "建造半径应为 8 格");
    assert!(
        in_build_radius(&w, &r, 0, BARRACKS, chained),
        "范围应随新建建筑扩展（链式扩建）"
    );

    // 敌建筑不计入己方建造范围。
    let mut w2 = world(10_000, vec![ent(1, 1, BARRACKS, 4, 4)]);
    w2.pending_placement.push((0, BARRACKS));
    assert!(
        !in_build_radius(&w2, &r, 0, BARRACKS, GridPos { x: 8, y: 4 }),
        "敌建筑不扩己方建造范围"
    );
}

#[test]
fn test_completed_building_pending_placement_not_build_means() {
    let r = rules();
    let m = map_data();
    let mut w = world(10_000, vec![conyard_ent(1, 0, CONYARD, 4, 4)]);
    apply_enqueue(&mut w, &r, 0, BARRACKS).expect("资金足够"); // cost 500 → 125 tick

    for _ in 0..125 {
        tick_production(&mut w, &r, &full_power());
    }

    // 完成未放置：只进 `pending_placement`，**不生成实体**——建造手段只存在于
    // 实体 `deploy` 域，未放置条目连实体都没有，数据结构层面即「不否决 rout」。
    assert!(q(&w, 0, ItemCategory::Building).is_empty());
    assert_eq!(w.pending_placement, vec![(0, BARRACKS)]);
    assert_eq!(w.entities.len(), 1, "完成未放置不得生成实体（除夹具建造厂外无新实体）");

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
    // 车厂夹具（Vehicle 生产前置，id 2）。
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 2, 3), ent(2, 0, WAR_FACTORY, 6, 3)]);
    // 两条类别队列**并行推进**：矿车（载具队列，1400 tick）、步兵（步兵队列，
    // 200 tick）——步兵先完成先出兵。
    apply_enqueue(&mut w, &r, 0, MINER).expect("资金足够"); // cost 1400
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够"); // cost 200

    for _ in 0..1_400 {
        tick_production(&mut w, &r, &full_power());
    }

    // 单位完成不进 pending_placement；类别队列各自完成清空（键随空移除）。
    assert!(w.pending_placement.is_empty(), "单位完成不进 pending_placement");
    assert!(w.queues.is_empty(), "两条类别队列各自完成清空");

    // 步兵先出兵（200 tick 先完成）：`miner: None`（无 mine_ore）。
    let inf_e = w.entities.get(&3).expect("步兵先出兵生成实体");
    assert_eq!(inf_e.kind, INFANTRY);
    assert_eq!(inf_e.hp, 125, "满血出厂");
    assert_eq!(inf_e.deploy, None);
    assert_eq!(inf_e.miner, None);

    // 矿车：`miner: Some`（mine_ore 有值 → `initial_miner_state` 建不变量）。
    let miner_e = w.entities.get(&4).expect("矿车出兵生成实体");
    assert_eq!(miner_e.owner, 0);
    assert_eq!(miner_e.kind, MINER);
    assert_eq!(miner_e.hp, 600, "满血出厂");
    assert_eq!(miner_e.deploy, None);
    assert_eq!(
        miner_e.miner.as_ref().map(|s| s.phase),
        Some(MinerPhase::Idle),
        "矿车态由 initial_miner_state 建立"
    );
    for (e, item) in [(miner_e, MINER), (inf_e, INFANTRY)] {
        assert_eq!(
            e.miner.is_some(),
            r.items[&item].mine_ore.is_some(),
            "不变量：miner Some ⟺ 条目 mine_ore 有值"
        );
    }

    // 出兵点 = 对应生产建筑**旁的第一个空位**（确定性环扫；不再叠在建造厂身上）。
    // 生产建筑锚点 = (2,3)（席位最小 id），步兵/矿车各自落在其相邻空位且互不重叠。
    let cell = |e: &engine::state::Entity| {
        (e.pos_x.0.div_euclid(COORD_SCALE), e.pos_y.0.div_euclid(COORD_SCALE))
    };
    let (ix, iy) = cell(inf_e);
    assert!(
        (ix - 2).abs() <= 6 && (iy - 3).abs() <= 6,
        "步兵应出现在生产建筑附近（实际 {ix},{iy}）"
    );
    let (mx, my) = cell(miner_e);
    assert_ne!((ix, iy), (mx, my), "两次出兵不得占同一格");
    assert_eq!(w.next_entity_id, 5, "两次出兵取 3/4，水位前进到 5");
}

// ===========================================================================
// 决议 ②（修正改写）：队列按「席位 × 类别」键控 + 入队校验口径
// ===========================================================================

#[test]
fn test_enqueue_deducts_cost_per_category_queue_and_validation() {
    let r = rules();
    // 夹具生产前置：兵营（Infantry）+ 建造厂（完成）（Building）。
    let mut w = world(1_000, vec![ent(1, 0, BARRACKS, 0, 0), conyard_ent(2, 0, CONYARD, 4, 0)]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("资金足够"); // −200
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("资金足够"); // −600

    assert_eq!(w.players[&0].funds, 1_000, "入队不扣款（渐进扣款：随进度）");
    // 队列按「席位 × 类别」键控（RA2 侧栏口径）：步兵/建筑各一条队列、独立推进。
    assert_eq!(
        q(&w, 0, ItemCategory::Infantry).iter().map(|e| e.item).collect::<Vec<_>>(),
        vec![INFANTRY],
        "步兵进（席位, Infantry）队列"
    );
    assert_eq!(
        q(&w, 0, ItemCategory::Building).iter().map(|e| e.item).collect::<Vec<_>>(),
        vec![POWER_PLANT],
        "建筑进（席位, Building）队列"
    );
    assert_eq!(
        q(&w, 0, ItemCategory::Infantry)[0],
        QueueEntry { item: INFANTRY, progress: 0, total: 200_000, paid: 0 }
    );

    // 同类别 FIFO 排队（v1 逐类别 VecDeque，逐 tick 只推进队首一条）。
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("余款足够");
    assert_eq!(w.players[&0].funds, 1_000, "排队同样不扣款");
    assert_eq!(
        q(&w, 0, ItemCategory::Infantry).iter().map(|e| e.item).collect::<Vec<_>>(),
        vec![INFANTRY, INFANTRY],
        "同类别 FIFO 排队"
    );

    // 校验口径：Err 路径绝不动世界。
    let funds_before = w.players[&0].funds;
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, MCV),
        Err(CmdError::NotProducible { item: MCV }),
        "建造手段类禁产（第一版禁第二基地）"
    );
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, REFINERY),
        Err(CmdError::QueueBusy { player: 0, item: REFINERY }),
        "建筑类别单槽：已有在建条目时拒绝再次入队"
    );
    // 欠款入队：把钱压到 100 也能排队（入队不验资金、不扣款）。
    w.players.get_mut(&0).unwrap().funds = 100;
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("欠款入队：资金 100 也能排步兵");
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, VEHICLE),
        Err(CmdError::NoProductionBuilding { player: 0, item: VEHICLE }),
        "生产前置：无车厂不得训载具（不入队不扣钱）"
    );
    assert_eq!(apply_enqueue(&mut w, &r, 0, 99), Err(CmdError::UnknownItem { item: 99 }));
    assert_eq!(apply_enqueue(&mut w, &r, 7, INFANTRY), Err(CmdError::NoSuchPlayer { player: 7 }));
    assert_eq!(w.players[&0].funds, 100, "欠款入队不扣款；Err 路径绝不动世界");
    let _ = funds_before;
    assert_eq!(q(&w, 0, ItemCategory::Infantry).len(), 3);
    assert_eq!(q(&w, 0, ItemCategory::Building).len(), 1);
}

/// 欠款入队：0 资金也能排上；没钱时停滞（progress/paid 不动）；注资后推进并完成。
#[test]
fn test_enqueue_without_funds_stalls_then_completes_when_funds_arrive() {
    let r = rules();
    let mut w = world(0, vec![ent(1, 0, BARRACKS, 0, 0), conyard_ent(2, 0, CONYARD, 4, 0)]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("0 资金也能入队（欠款入队）");
    assert_eq!(q(&w, 0, ItemCategory::Infantry).len(), 1);

    let power = full_power();
    for _ in 0..5 {
        tick_production(&mut w, &r, &power);
    }
    let e = &q(&w, 0, ItemCategory::Infantry)[0];
    assert_eq!((e.progress, e.paid), (0, 0), "没钱：停滞、不扣款");
    assert_eq!(w.players[&0].funds, 0);

    w.players.get_mut(&0).unwrap().funds = 1_000;
    for _ in 0..200 {
        tick_production(&mut w, &r, &power);
    }
    assert!(q(&w, 0, ItemCategory::Infantry).is_empty(), "注资后应该完成");
    assert_eq!(w.players[&0].funds, 800, "只按进度实扣 200");
}

/// 半途断钱：停滞不扣款（paid 不变、资金 0）；钱到继续并完成，累计只扣造价。
#[test]
fn test_partial_payment_stalls_without_deducting_then_resumes() {
    let r = rules();
    let mut w = world(40, vec![ent(1, 0, BARRACKS, 0, 0), conyard_ent(2, 0, CONYARD, 4, 0)]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("欠款入队");
    let power = full_power();
    for _ in 0..20 {
        tick_production(&mut w, &r, &power);
    }
    let e = q(&w, 0, ItemCategory::Infantry)[0].clone();
    assert_eq!(e.paid, 40, "40 块全部按进度付掉");
    assert_eq!(w.players[&0].funds, 0);
    assert!(e.progress > 0 && e.progress < e.total);

    let stalled = e.progress;
    for _ in 0..10 {
        tick_production(&mut w, &r, &power);
    }
    let e2 = q(&w, 0, ItemCategory::Infantry)[0].clone();
    assert_eq!(e2.progress, stalled, "断钱停滞（不推进）");
    assert_eq!(e2.paid, 40, "断钱不扣款");
    assert_eq!(w.players[&0].funds, 0);

    w.players.get_mut(&0).unwrap().funds = 500;
    for _ in 0..60 {
        tick_production(&mut w, &r, &power);
    }
    assert!(q(&w, 0, ItemCategory::Infantry).is_empty(), "注资后完成");
    assert_eq!(w.players[&0].funds, 340, "补扣剩余 160");
}

/// 同类别队列上限 100（单位类别）：第 101 条 `QueueFull`，且不动世界；其它类别互不影响。
#[test]
fn test_unit_queue_cap_is_100_per_category() {
    let r = rules();
    let mut w = world(
        0,
        vec![
            ent(1, 0, BARRACKS, 0, 0),
            conyard_ent(2, 0, CONYARD, 4, 0),
        ],
    );
    for _ in 0..100 {
        apply_enqueue(&mut w, &r, 0, INFANTRY).expect("前 100 条可入队");
    }
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, INFANTRY),
        Err(CmdError::QueueFull { player: 0 }),
        "第 101 条拒绝"
    );
    assert_eq!(q(&w, 0, ItemCategory::Infantry).len(), 100);
    assert_eq!(w.players[&0].funds, 0, "Err 路径不动资金");
    // 建筑单槽仍独立生效
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("建筑类别不占单位队列名额");
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, REFINERY),
        Err(CmdError::QueueBusy { player: 0, item: REFINERY })
    );
}

// ===========================================================================
// 生产前置（裁定）：对应类别须有「已完成」生产建筑，在建期间语义失败拒绝
// ===========================================================================

/// `Build`/`Train` 生产前置（裁定）：对应类别（[`ItemDef::produces`]）须有
/// **已完成**生产建筑——无生产建筑拒绝；建造厂**在建期间拒绝**（不入队不扣
/// 资金，「部署后变为建造厂（完成）才能展开建造」）；`complete_construction`
/// 后放行；他席位生产建筑不计入（归属过滤）。全程 `Err` 绝不动世界。
#[test]
fn test_enqueue_requires_completed_producer_building() {
    let r = rules();
    let mut w = world(10_000, vec![ent(1, 0, POWER_PLANT, 0, 0)]);

    // 无建造厂：Building 类别一律拒绝（不入队不扣钱）。
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, POWER_PLANT),
        Err(CmdError::NoProductionBuilding { player: 0, item: POWER_PLANT }),
        "无已完成建造厂不得造建筑"
    );
    assert_eq!(w.players[&0].funds, 10_000, "拒绝不扣钱");
    assert!(w.queues.is_empty(), "拒绝不入队");

    // 建造厂（在建）：同样拒绝——在建期间 Build 语义失败。
    w.entities.insert(2, {
        let mut e = ent(2, 0, CONYARD, 4, 0);
        e.deploy = Some(DeployState::BuildingUnderConstruction { progress: 9, from_item: MCV, orig: GridPos { x: 4, y: 0 } });
        e
    });
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, REFINERY),
        Err(CmdError::NoProductionBuilding { player: 0, item: REFINERY }),
        "在建期间 Build 语义失败拒绝（不入队不扣资金）"
    );
    assert_eq!(w.players[&0].funds, 10_000, "在建拒绝不扣钱");

    // 归属过滤：他席位的建造厂不算数。
    w.players.insert(1, PlayerState { funds: 10_000 });
    w.entities.insert(3, conyard_ent(3, 1, CONYARD, 8, 0));
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, POWER_PLANT),
        Err(CmdError::NoProductionBuilding { player: 0, item: POWER_PLANT }),
        "他席位生产建筑不计入"
    );

    // 施工完成 → 放行：`complete_construction` 后 Build 可入队（扣全款）。
    complete_construction(&mut w, 2).expect("在建 → 完成");
    assert_eq!(apply_enqueue(&mut w, &r, 0, REFINERY), Ok(()), "完成后可 Build");
    assert_eq!(w.players[&0].funds, 10_000, "入队不扣款（渐进扣款：随进度）");

    // 单位类别同理：无兵营/车厂拒绝（放置即完成的普通建筑放行）。
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, INFANTRY),
        Err(CmdError::NoProductionBuilding { player: 0, item: INFANTRY }),
        "无兵营不得训步兵"
    );
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, MINER),
        Err(CmdError::NoProductionBuilding { player: 0, item: MINER }),
        "无车厂不得训载具"
    );
    w.entities.insert(4, ent(4, 0, BARRACKS, 0, 8));
    assert_eq!(apply_enqueue(&mut w, &r, 0, INFANTRY), Ok(()), "兵营（放置即完成）放行");
    w.entities.insert(5, ent(5, 0, WAR_FACTORY, 4, 8));
    assert_eq!(apply_enqueue(&mut w, &r, 0, MINER), Ok(()), "车厂（放置即完成）放行");
}

// ===========================================================================
// 修正 ⑤：category / produces 参与 ruleset_hash（编码 + 扰动差分）
// ===========================================================================

#[test]
fn test_ruleset_hash_includes_category_and_produces() {
    let r = rules();
    let h0 = r.hash();
    assert_eq!(h0, r.hash(), "同规则集必须同哈希");

    // category 扰动必变（判别口径 = 规则破坏性变更）。
    let mut r2 = rules();
    r2.items.get_mut(&VEHICLE).unwrap().category = ItemCategory::Building;
    assert_ne!(r2.hash(), h0, "category 必须计入 ruleset_hash");

    // 三类别两两不同哈希（编码单射：标签互异）。
    for (a, b) in [
        (ItemCategory::Building, ItemCategory::Infantry),
        (ItemCategory::Building, ItemCategory::Vehicle),
        (ItemCategory::Infantry, ItemCategory::Vehicle),
    ] {
        let mut ra = rules();
        ra.items.get_mut(&VEHICLE).unwrap().category = a;
        let mut rb = rules();
        rb.items.get_mut(&VEHICLE).unwrap().category = b;
        assert_ne!(ra.hash(), rb.hash(), "ItemCategory 取值必须两两不同哈希: {a:?} vs {b:?}");
    }

    // produces 扰动必变（类别值）。
    let mut r3 = rules();
    r3.items.get_mut(&BARRACKS).unwrap().produces = Some(ItemCategory::Vehicle);
    assert_ne!(r3.hash(), h0, "produces 类别值必须计入 ruleset_hash");

    // produces 有无（Some → None）。
    let mut r4 = rules();
    r4.items.get_mut(&BARRACKS).unwrap().produces = None;
    assert_ne!(r4.hash(), h0, "produces 有无必须计入 ruleset_hash");

    // produces 有无（None → Some）。
    let mut r5 = rules();
    r5.items.get_mut(&MINER).unwrap().produces = Some(ItemCategory::Infantry);
    assert_ne!(r5.hash(), h0, "produces None→Some 必须计入 ruleset_hash");
}


/// 取消生产：单位逐条撤回（全额退未开工条目）、建筑单槽撤回并按进度退款。
#[test]
fn test_cancel_production_refunds_and_frees_slot() {
    use engine::economy::production::{apply_cancel_production, apply_enqueue, tick_production};

    let r = rules();
    let mut w = world(1_000, vec![ent(1, 0, BARRACKS, 0, 0), conyard_ent(2, 0, CONYARD, 4, 0)]);
    let funds0 = w.players[&0].funds;

    // 渐进扣款：入队不扣钱；推进 1 tick 后队首已付 4（200 × 4000 / 200000）。
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("步兵 1");
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("步兵 2");
    assert_eq!(w.players[&0].funds, funds0, "入队不扣款");
    tick_production(&mut w, &r, &full_power());
    assert_eq!(w.players[&0].funds, funds0 - 4, "按进度付款");
    assert_eq!(
        w.queues.get(&(0, ItemCategory::Infantry)).map(|q| q.len()),
        Some(2),
        "两条在队"
    );

    // 取消最后一条（未开工、已付 0）→ 无退款；队列剩一条。
    apply_cancel_production(&mut w, &r, 0, ItemCategory::Infantry).expect("取消一条");
    assert_eq!(w.players[&0].funds, funds0 - 4, "未开工条目无款可退");
    assert_eq!(
        w.queues.get(&(0, ItemCategory::Infantry)).map(|q| q.len()),
        Some(1),
        "仍保留一条"
    );

    // 取消剩下那条（已付 4）→ 退回 4。
    apply_cancel_production(&mut w, &r, 0, ItemCategory::Infantry).expect("取消剩下一条");
    assert_eq!(w.players[&0].funds, funds0, "退已付金额");
    assert!(!w.queues.contains_key(&(0, ItemCategory::Infantry)), "空队列移除键");

    // 建筑单槽：入队后拒绝第二条；取消后槽位释放。
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("电厂入队");
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, REFINERY),
        Err(CmdError::QueueBusy { player: 0, item: REFINERY }),
        "单槽占用中"
    );
    tick_production(&mut w, &r, &full_power());
    let paid = w.queues[&(0, ItemCategory::Building)][0].paid;
    assert!(paid > 0, "建筑也在按进度付款");
    let before_cancel = w.players[&0].funds;
    apply_cancel_production(&mut w, &r, 0, ItemCategory::Building).expect("取消建筑");
    assert_eq!(w.players[&0].funds, before_cancel + paid, "退已付款");
    assert!(
        !w.queues.contains_key(&(0, ItemCategory::Building)),
        "队列清空即移除键（不变量）"
    );

    // 空队列取消 → QueueEmpty（语义失败，不动世界）。
    assert_eq!(
        apply_cancel_production(&mut w, &r, 0, ItemCategory::Building),
        Err(CmdError::QueueEmpty { player: 0 })
    );
}


/// 出兵点偏向地图中心：8×8 地图、兵营在 (1,1)，新兵应落在 (3,3)
/// （旧字典序会落到左上角的 (0,0) 一带）。
#[test]
fn test_spawn_prefers_map_center() {
    let r = rules();
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 1, 1)]);
    w.map = MapState::new(8, 8, vec![1; 64], BTreeMap::new());
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("步兵入队");
    for _ in 0..300 {
        tick_production(&mut w, &r, &full_power());
        if w.entities.len() > 1 {
            break;
        }
    }
    let inf = w.entities.values().find(|e| e.kind == INFANTRY).expect("步兵已出兵");
    let cell = (inf.pos_x.0.div_euclid(COORD_SCALE), inf.pos_y.0.div_euclid(COORD_SCALE));
    assert_eq!(cell, (3, 3), "出兵点应偏向地图中心（8×8 的中心方向）");
}

/// 出兵点：单位应出现在**对应生产建筑旁**的空位，而不是叠在建造厂身上。
#[test]
fn test_units_spawn_next_to_their_producer_not_on_conyard() {
    use engine::economy::production::{apply_enqueue, tick_production};

    let r = rules();
    // 建造厂(4,0 3×2) + 兵营(0,0 2×2) + 车厂(8,0 3×2)；资金充足。
    let mut w = world(
        10_000,
        vec![
            conyard_ent(1, 0, CONYARD, 4, 0),
            ent(2, 0, BARRACKS, 0, 0),
            ent(3, 0, WAR_FACTORY, 8, 0),
        ],
    );
    let barracks_cell = (0i64, 0i64);
    let conyard_cell = (4i64, 0i64);

    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("步兵入队");
    // 进度推满（全速 1000‰/tick，cost 200 → 200 tick），触发完成出兵。
    for _ in 0..260 {
        tick_production(&mut w, &r, &full_power());
        if w.entities.len() > 3 {
            break;
        }
    }
    let inf = w
        .entities
        .values()
        .find(|e| e.kind == INFANTRY)
        .expect("步兵已出厂");
    let (ix, iy) = (inf.pos_x.0.div_euclid(COORD_SCALE), inf.pos_y.0.div_euclid(COORD_SCALE));
    let dx = (ix - barracks_cell.0).abs() + (iy - barracks_cell.1).abs();
    assert!(dx <= 6, "步兵应出现在兵营附近（实际 {ix},{iy}）");
    assert!(
        (ix, iy) != conyard_cell && !(ix >= 4 && ix < 7 && iy >= 0 && iy < 2),
        "步兵不得叠在建造厂上"
    );

    // 第二个步兵应换一个格子（不叠在一起）。
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("第二个步兵入队");
    for _ in 0..260 {
        tick_production(&mut w, &r, &full_power());
        if w.entities.values().filter(|e| e.kind == INFANTRY).count() > 1 {
            break;
        }
    }
    let mut cells: Vec<(i64, i64)> = w
        .entities
        .values()
        .filter(|e| e.kind == INFANTRY)
        .map(|e| (e.pos_x.0.div_euclid(COORD_SCALE), e.pos_y.0.div_euclid(COORD_SCALE)))
        .collect();
    cells.sort();
    cells.dedup();
    assert_eq!(cells.len(), 2, "两个步兵占不同格（不重叠）");
}


// ===========================================================================
// P6 R1 / R3：队列上限/生产速率读规则表；载具 hp 钉死新值
// ===========================================================================

#[test]
fn test_queue_cap_from_rules() {
    let mut r = rules();
    r.max_queue_per_category = 3;
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0)]);
    for _ in 0..3 {
        apply_enqueue(&mut w, &r, 0, INFANTRY).expect("前 3 条应入队");
    }
    let err = apply_enqueue(&mut w, &r, 0, INFANTRY).expect_err("第 4 条应满");
    assert!(matches!(err, CmdError::QueueFull { player: 0 }), "应 QueueFull：{err:?}");
}

#[test]
fn test_production_rate_from_rules() {
    let mut r = rules();
    r.production_rate_permille = 1000;
    let mut w = world(10_000, vec![ent(1, 0, BARRACKS, 0, 0)]);
    apply_enqueue(&mut w, &r, 0, INFANTRY).expect("入队");
    // 步兵 cost 200 → total 200_000；1000‰ 全局速率 × 充足电力 1000‰ = 1000/tick → 200 tick。
    for _ in 0..199 {
        tick_production(&mut w, &r, &full_power());
    }
    assert_eq!(w.entities.len(), 1, "199 tick 时尚未出兵");
    tick_production(&mut w, &r, &full_power());
    assert_eq!(w.entities.len(), 2, "第 200 tick 完成出兵");
}

#[test]
fn test_first_toml_vehicle_stats() {
    let r = rules();
    let v = r.items.get(&VEHICLE).expect("载具条目");
    assert_eq!(v.hp, 550, "R3：载具 hp 300→550（钉死数据表）");
    assert_eq!(v.cost, 700);
}

/// 防御建筑前置：机枪碉堡/反坦克炮塔须有**已完成的兵营**才能入队。
#[test]
fn test_defense_buildings_require_completed_barracks() {
    let r = rules();
    const BUNKER: ItemId = 10;
    const ANTI_TANK: ItemId = 11;
    const BARRACKS: ItemId = 6;
    // 有建造厂但没有兵营：两个防御建筑都拒入队（MissingPrerequisite）。
    for item in [BUNKER, ANTI_TANK] {
        let mut w = world(10_000, vec![conyard_ent(1, 0, CONYARD, 0, 0)]);
        assert_eq!(
            apply_enqueue(&mut w, &r, 0, item),
            Err(CmdError::MissingPrerequisite { player: 0, item, requires: BARRACKS }),
            "无兵营不得入队防御建筑 {item}"
        );
        assert!(q(&w, 0, ItemCategory::Defense).is_empty(), "拒绝不得动队列");
    }
    // 兵营完成后可入队（防御建筑独立队列；两次分别测）。
    for item in [BUNKER, ANTI_TANK] {
        let mut w = world(
            10_000,
            vec![
                conyard_ent(1, 0, CONYARD, 0, 0),
                conyard_ent(2, 0, BARRACKS, 10, 10),
            ],
        );
        apply_enqueue(&mut w, &r, 0, item).expect("兵营完成后应可造防御建筑");
        assert_eq!(q(&w, 0, ItemCategory::Defense).len(), 1);
        assert!(q(&w, 0, ItemCategory::Building).is_empty(), "不得混入核心建筑队列");
    }
}

/// 四栏独立队列：核心建筑在造/待放置不阻塞防御建筑，反之亦然；
/// 同一栏仍各自单槽；完成同 tick 各进 pending；取消按栏隔离。
#[test]
fn test_defense_and_building_queues_are_independent() {
    use engine::economy::production::apply_cancel_production;
    const BUNKER: ItemId = 10;
    let r = rules();
    let mut r = r;
    // 加速到瞬间完成，省循环。
    r.production_rate_permille = 1_000_000;
    let mut w = world(
        10_000,
        vec![
            conyard_ent(1, 0, CONYARD, 0, 0),
            conyard_ent(2, 0, BARRACKS, 10, 10),
        ],
    );
    // 核心建筑在造时，防御建筑仍可入队。
    apply_enqueue(&mut w, &r, 0, POWER_PLANT).expect("核心建筑可入队");
    apply_enqueue(&mut w, &r, 0, BUNKER).expect("核心建筑在造时防御建筑仍可入队");
    assert_eq!(q(&w, 0, ItemCategory::Building).len(), 1);
    assert_eq!(q(&w, 0, ItemCategory::Defense).len(), 1);
    // 各自同栏单槽仍生效。
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, WAR_FACTORY),
        Err(CmdError::QueueBusy { player: 0, item: WAR_FACTORY })
    );
    assert_eq!(
        apply_enqueue(&mut w, &r, 0, BUNKER),
        Err(CmdError::QueueBusy { player: 0, item: BUNKER })
    );
    // 两条队列同 tick 并行推进完成 → 两个待放置并存。
    for _ in 0..5 {
        tick_production(&mut w, &r, &full_power());
    }
    assert!(w.queues.is_empty(), "两条队列均已完成");
    assert_eq!(
        w.pending_placement,
        vec![(0, POWER_PLANT), (0, BUNKER)],
        "核心建筑与防御建筑各自进入待放置"
    );
    // 待放置也按栏占用：核心建筑 pending 不挡防御建筑，但同栏新单被挡。
    let mut w2 = w.clone();
    assert!(apply_enqueue(&mut w2, &r, 0, POWER_PLANT).is_err());
    assert!(apply_enqueue(&mut w2, &r, 0, BUNKER).is_err());
    // 取消核心栏的待放置只移除核心建筑并退款，不动防御待放置。
    let funds_before = w2.players[&0].funds;
    apply_cancel_production(&mut w2, &r, 0, ItemCategory::Building).expect("取消核心待放置");
    assert_eq!(w2.pending_placement, vec![(0, BUNKER)]);
    assert_eq!(
        w2.players[&0].funds,
        funds_before + r.items[&POWER_PLANT].cost,
        "只退核心建筑全款"
    );
}

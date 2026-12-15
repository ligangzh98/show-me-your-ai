//! 规约 M1-UNIT power 1/3 + 附录用例 5/6/7：电力最小闭环（Task 11，**按席位结算**）。
//!
//! 用例（规约「economy_power.rs 电力硬约束」+ 预审修正裁决 ①②③）：
//! 1. `test_power_building_under_construction_no_consume_no_provide`：
//!    在建实体**不计供电、不计耗电**；建成后**当 tick 结算不追补**、
//!    **下一个 tick 结算**才计入（附录用例 7）。结算**按席位归集**——供需各归各的。
//! 2. `test_low_power_non_zero_floor`：严重缺电生产降速但**不归零**（下限读
//!    规则表 `low_power_floor_permille`，默认 250‰ = 1/4）；断电仍可以 1/4 速造电厂
//!    自救（附录用例 6）；**含建筑生产同罚**。
//! 3. `test_power_settle_before_tick_step`：电力供需结算发生在 tick 步进
//!    **之前**——结算读 tick 开始时的实体集合快照、步进中完成的建筑不追补
//!    当 tick 结算、下一 tick 结算生效；`Engine::step` 每 tick 结算一次。
//! 4. `test_power_settles_per_seat`（修正 ①）：两席位互不影响——A 断电走地板、
//!    B 充足不被牵连（旧全局口径会把两侧合并）；资金（`PlayerState::funds`）与
//!    生产速度**各按各的**。
//! 5. `test_low_power_floor_ruleset_data_and_hash`（修正 ②）：扰动
//!    `low_power_floor_permille` → `ruleset_hash` 必变；`floor = 400` 时断电降档
//!    钳到 400 而非 250（证明读的是数据不是常量）。
//!
//! 结算口径（决议 2）：「建成下一 tick 计入」= **状态判定**的天然时序——结算
//! 发生在模拟步进前（`step()` ⓪ 相位），施工完成发生在模拟步进阶段（②），
//! 当 tick 结算已定格、下一 tick 的结算自然生效（无需完成时间戳）。
//!
//! 夹具口径（修正 ③，**诚实夹具**）：世界内「建造中」态只存在于 **MCV 部署链**
//! （`Some(BuildingUnderConstruction)` ⟺ 建造手段类在建，`kind` = 建造厂条目），
//! 故在建夹具一律用**部署链实体**（`kind = CONYARD`、`from_item = MCV`，即
//! `apply_deploy` 生效后的真实状态）+ **测试本地规则表**改建造厂条目 `power`
//! （真实表该值为 0，非零才能观察到谓词两侧分支）；**不再给普通建筑挂在建态**
//! （违反 `Some ⟺ 建造手段类` 不变量）。普通建筑（Task 12）恒 `None`
//! （完成即放置），放置生效的建筑下一 tick 结算计入。
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`，时间只用逻辑 tick。

use std::collections::BTreeMap;

use engine::{
    complete_construction, hash_state, production_speed_permille, settle_power, DeployState, Engine,
    EngineConfig, Entity, EntityId, Fixed, GridPos, ItemId, MapData, MapState, MoveIntegrator, PlayerId,
    PlayerState, PowerState, RngState, Ruleset, WorldState, COORD_SCALE, POWER_SUFFICIENT_PERMILLE,
    PRODUCTION_SPEED_FLOOR_PERMILLE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;

/// 数据表电力口径（钉死 first.toml 的 power 值；改动 = 规则破坏性变更）。
const PLANT_POWER: i64 = 100;
const REFINERY_POWER: i64 = -60;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应加载")
}

/// 测试本地规则表：改**建造厂条目** `power`（部署链在建实体的电力值；真实表为 0，
/// 非零才能观察「在建两侧不计」的谓词）。两侧各用一个符号覆盖供电/耗电分支。
fn rules_conyard_power(power: i64) -> Ruleset {
    let mut r = rules();
    r.items.get_mut(&CONYARD).expect("建造厂条目应存在").power = power;
    r
}

/// 实体构造（`pos` = 占地矩形左上角格；部署态显式传入）。
fn ent(
    id: EntityId,
    owner: PlayerId,
    kind: ItemId,
    gx: i64,
    gy: i64,
    deploy: Option<DeployState>,
) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 600,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        deploy,
        miner: None,
    }
}

/// **部署链**在建夹具（诚实夹具，修正 ③）：`kind` = 建造厂条目、
/// `deploy` = `BuildingUnderConstruction { from_item: MCV }` —— 即 `apply_deploy`
/// 生效后的真实状态，满足 `Some(_) ⟺ 建造手段类` 不变量。
fn deploying_conyard(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(
        id,
        owner,
        CONYARD,
        gx,
        gy,
        Some(DeployState::BuildingUnderConstruction { progress: 0, from_item: MCV, orig: GridPos { x: gx as i32, y: gy as i32 } }),
    )
}

/// 世界：实体表（结算只读实体与规则表，玩家表/矿脉无关）。
fn world(entities: Vec<Entity>) -> WorldState {
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    WorldState {
        tick: 0,
        rng: RngState(0),
        players: BTreeMap::new(),
        queues: BTreeMap::new(),
        entities: ents,
        map: MapState::new(0, 0, Vec::new(), BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

// ===========================================================================
// 规约 M1-UNIT power 1/3：在建实体不计供需；建成下一 tick 才计入（按席位）
// ===========================================================================

/// 在建实体**不计供电、不计耗电**（自救链条硬约束：造电厂这个动作本身不被
/// 断电封路）；已建实体按条目 `power` 归集到**所属席位**（正 = 供电、负 = 耗电，
/// **按席位结算**——供电只归建方）；建成后**当 tick 结算不追补**、
/// **下一个 tick 结算**才计入（附录用例 7）。
///
/// 夹具（修正 ③）：在建态只挂**部署链建造厂**（`kind = CONYARD`、`from_item = MCV`），
/// 电力值由测试本地规则表给建造厂条目（供电侧 +100 / 耗电侧 −50）——不给普通
/// 建筑挂 `BuildingUnderConstruction`（违反 `Some ⟺ 建造手段类` 不变量）。
#[test]
fn test_power_building_under_construction_no_consume_no_provide() {
    // 测试本地规则表：建造厂条目两侧各给非零 power，让「在建不计」可观察。
    let r_supply = rules_conyard_power(PLANT_POWER); // 在建若误计 → A 供给多 100
    let r_demand = rules_conyard_power(REFINERY_POWER); // −60：在建若误计 → A 需求多 60

    // 实体：A（席位 0）已建电厂 + 已建精炼 + **在建建造厂（部署链）**；
    //       B（席位 1）已建电厂。
    let mut w = world(vec![
        ent(1, 0, POWER_PLANT, 0, 0, None),
        ent(2, 1, POWER_PLANT, 4, 0, None),
        ent(3, 0, REFINERY, 8, 0, None),
        deploying_conyard(4, 0, 0, 4),
    ]);

    // tick N 步进前结算（供电侧规则表）：在建建造厂不计供电（否则 A = 200）。
    let tick_n = settle_power(&mut w, &r_supply);
    assert_eq!(
        tick_n[&0],
        PowerState { supply: PLANT_POWER, demand: REFINERY_POWER.abs() },
        "A：在建不计供电；已建按条目 power 合计（按席位归集）"
    );
    assert_eq!(
        tick_n[&1],
        PowerState { supply: PLANT_POWER, demand: 0 },
        "B：自己的供电只归自己（A 的在建实体不串到 B）"
    );
    assert_eq!(tick_n.len(), 2, "只含拥有实体的席位");

    // 耗电侧规则表（同一世界，只改建造厂条目符号）：在建建造厂不计耗电。
    let tick_n_demand = settle_power(&mut w, &r_demand);
    assert_eq!(
        tick_n_demand[&0],
        PowerState { supply: PLANT_POWER, demand: REFINERY_POWER.abs() },
        "A：在建不计耗电（否则 A 需求 = 100）"
    );

    // 施工完成（真实时序：模拟步进阶段推进施工）。
    complete_construction(&mut w, 4).expect("在建建造厂 → 完成");

    // 结算发生在步进**之前**：tick N 的结算已定格——完成当 tick **不追补**
    // （「下 tick 生效」确定性口径，不得同 tick 追补）。
    assert_eq!(
        tick_n[&0],
        PowerState { supply: PLANT_POWER, demand: REFINERY_POWER.abs() },
        "完成当 tick 的既有结算结果不得被步进中的完成改写（不追补）"
    );

    // 下一 tick 的结算：完成的建造厂计入（供电侧 +100、耗电侧 +50，各按各的规则表）。
    w.tick += 1;
    let tick_n1 = settle_power(&mut w, &r_supply);
    assert_eq!(
        tick_n1[&0],
        PowerState { supply: 2 * PLANT_POWER, demand: REFINERY_POWER.abs() },
        "建成自下一 tick 的结算起计入供给"
    );
    let tick_n1_demand = settle_power(&mut w, &r_demand);
    assert_eq!(
        tick_n1_demand[&0],
        PowerState { supply: PLANT_POWER, demand: 2 * REFINERY_POWER.abs() },
        "建成自下一 tick 的结算起计入需求"
    );
    assert_eq!(
        tick_n1[&1],
        PowerState { supply: PLANT_POWER, demand: 0 },
        "席位 B 不受 A 建成影响"
    );
}

// ===========================================================================
// 规约 M1-UNIT power 2/3 + 附录用例 6：低电非零下限（含建筑生产同罚）
// ===========================================================================

/// 严重缺电生产速度下降但**不降到 0**（下限读规则表 `low_power_floor_permille`，
/// 默认 250‰ = 1/4）：充足 1000‰、不足按 `supply * 1000 / demand`（trunc）降档、
/// clamp 到 [下限, 1000]；断电自救场景（在建实体不计供电 → 全断电）建筑生产走
/// 同一地板值——**含建筑生产同罚**（电厂自身建造与单位生产消费同一
/// `production_speed_permille`），永远能慢慢造出电厂自救，不产生「断电即慢性死亡」
/// 软死局。
#[test]
fn test_low_power_non_zero_floor() {
    let r = rules();
    // 档位表（权威千分比整数，禁浮点；下限读 `r` 的规则表数据）。
    assert_eq!(
        production_speed_permille(&PowerState { supply: 100, demand: 100 }, &r),
        1000,
        "恰好持平 = 充足"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 250, demand: 100 }, &r),
        1000,
        "供给富余 = 充足"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 0, demand: 0 }, &r),
        1000,
        "无需求 = 充足"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 50, demand: 100 }, &r),
        500,
        "缺一半 → 500‰"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 500, demand: 1500 }, &r),
        333,
        "降档按 trunc 截断（500000/1500 = 333.3 → 333，非四舍五入）"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 25, demand: 100 }, &r),
        250,
        "恰在下限"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 10, demand: 100 }, &r),
        250,
        "严重缺电 clamp 到下限（不按 100‰ 继续跌）"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 0, demand: 50 }, &r),
        250,
        "完全断电非零下限"
    );

    // 下限口径：设计写死默认 250‰ = 1/4，数据字段默认取它、且恒非零。
    assert_eq!(PRODUCTION_SPEED_FLOOR_PERMILLE, 250, "默认下限 = 1/4（设计写死值）");
    assert!(PRODUCTION_SPEED_FLOOR_PERMILLE > 0, "非零下限——断电不归零");
    assert_eq!(
        r.low_power_floor_permille,
        PRODUCTION_SPEED_FLOOR_PERMILLE,
        "first.toml 显式下限 = 设计默认 250（数据驱动，非常量）"
    );
    assert!(
        production_speed_permille(&PowerState { supply: 0, demand: i64::MAX }, &r) > 0,
        "极端缺口也不归零（自救链条闭合）"
    );
    assert!(
        production_speed_permille(&PowerState { supply: -1, demand: i64::MAX }, &r)
            >= r.low_power_floor_permille,
        "异常输入也钳在下限之上（饱和口径）"
    );

    // 断电自救（附录用例 6/7）：在建建造厂（不计供电）+ 已建精炼（耗电 50）
    // → 全断电；生产速度走规则表下限——**建筑生产（电厂自身建造）同罚但不停**。
    let rc = rules_conyard_power(PLANT_POWER);
    let mut w = world(vec![
        deploying_conyard(1, 0, 0, 0),
        ent(2, 0, REFINERY, 4, 0, None),
    ]);
    let p = settle_power(&mut w, &rc);
    assert_eq!(
        p[&0],
        PowerState { supply: 0, demand: REFINERY_POWER.abs() },
        "在建建造厂不计供电 → 断电场景"
    );
    let speed = production_speed_permille(&p[&0], &rc);
    assert_eq!(
        speed,
        rc.low_power_floor_permille,
        "断电时建筑生产（电厂自身建造）消费同一规则表下限——含建筑生产同罚"
    );
    assert!(speed > 0, "生产减速但不停 → 断电方永远能慢慢造出电厂自救");
}

// ===========================================================================
// 规约 M1-UNIT power 3/3：电力供需结算发生在 tick 步进之前
// ===========================================================================

/// 结算时点（设计写死）：供需每 tick 在模拟步进**之前**结算，基于该 tick
/// 开始时的实体集合——① 结算纯读不改世界；② 步进中完成的建筑**不追补**
/// 当 tick 已定格的结算结果；③ 下一 tick 结算才生效（决议 2 的天然时序口径，
/// 无需完成时间戳）；④ `Engine::step` ⓪ 相位每 tick 调用结算一次。
#[test]
fn test_power_settle_before_tick_step() {
    // 测试本地规则表：建造厂条目正供电（在建若计 → 供给多 100）。
    let r = rules_conyard_power(PLANT_POWER);
    // 起点：已建精炼（耗电 50）+ **在建建造厂（部署链夹具，不计供电）**。
    let mut w = world(vec![
        ent(1, 0, REFINERY, 0, 0, None),
        deploying_conyard(2, 0, 4, 0),
    ]);

    // ① 步进前结算：读 **tick 开始时**的实体集合快照；纯读不改世界状态。
    let h = hash_state(&w);
    let tick_n = settle_power(&mut w, &r);
    assert_eq!(
        tick_n[&0],
        PowerState { supply: 0, demand: REFINERY_POWER.abs() },
        "结算读 tick 开始时快照（在建建造厂不计供电）"
    );
    assert_eq!(hash_state(&w), h, "结算纯读，不改权威状态（不入哈希的派生态）");

    // ② 模拟步进阶段：施工完成 + tick 推进（真实 `step()` 中施工完成由生产
    //    系统在步进阶段推进）。
    complete_construction(&mut w, 2).expect("在建建造厂 → 完成");
    w.tick += 1;

    // 结算发生在步进**之前**：tick N 的结算已定格——完成当 tick 供给不计。
    assert_eq!(
        tick_n[&0].supply,
        0,
        "完成当 tick 供给不计（结算在步进前已定格，不追补）"
    );

    // ③ 下一 tick 步进前结算：完成的建造厂计入供电。
    let tick_n1 = settle_power(&mut w, &r);
    assert_eq!(
        tick_n1[&0],
        PowerState { supply: PLANT_POWER, demand: REFINERY_POWER.abs() },
        "下一 tick 结算计入供电"
    );

    // ④ Engine 接线：结算只发生在 `step()` ⓪ 相位——构造后尚未结算（None），
    //    每次 `step()` 结算一次并可观察（空世界 → 空席位表）。
    let mut e = Engine::new(
        EngineConfig::default(),
        0xDEAD_BEEF_CAFE_F00D,
        MapData {
            w: 4,
            h: 4,
            walk: vec![1; 16],
            build: vec![1; 16],
            ore: vec![0; 16],
            ore_regen_per_tick: 0,
            initial: Vec::new(),
        },
        Ruleset::default(),
    )
    .expect("构造引擎不应失败");
    assert_eq!(e.power(), None, "构造后尚未结算（结算只发生在 step ⓪ 相位）");
    e.step();
    assert_eq!(
        e.power(),
        Some(BTreeMap::new()),
        "step() 必在步进前完成结算并刷新缓存（空世界 = 空席位表）"
    );
    e.step();
    assert_eq!(
        e.power(),
        Some(BTreeMap::new()),
        "每 tick 结算一次"
    );
}

// ===========================================================================
// 预审修正 ①：电力按席位结算——A 断电、B 充足，互不影响
// ===========================================================================

/// **按席位结算**（正确性口径）：A（席位 0）只有精炼 → 自己断电走地板速度；
/// B（席位 1）电厂 + 精炼 → 自己充足走 1000‰——**A 的断电不牵连 B**（旧全局
/// 合并口径会把两侧相抵成 `{100, 100}`，双方都判充足，掩盖 A 的断电）。
/// 资金本就是每席位 `PlayerState::funds`，结算纯读不碰玩家表（各记各的）。
#[test]
fn test_power_settles_per_seat() {
    let r = rules();
    let mut w = world(vec![
        ent(1, 0, REFINERY, 0, 0, None),
        ent(2, 1, POWER_PLANT, 4, 0, None),
        ent(3, 1, REFINERY, 8, 0, None),
    ]);
    w.players.insert(0, PlayerState { funds: 100 });
    w.players.insert(1, PlayerState { funds: 999 });

    let p = settle_power(&mut w, &r);
    assert_eq!(
        p[&0],
        PowerState { supply: 0, demand: REFINERY_POWER.abs() },
        "A 只按自己的实体结算（无供电）"
    );
    assert_eq!(
        p[&1],
        PowerState { supply: PLANT_POWER, demand: REFINERY_POWER.abs() },
        "B 的供电只归 B，不外借给 A"
    );
    assert_eq!(
        production_speed_permille(&p[&0], &r),
        PRODUCTION_SPEED_FLOOR_PERMILLE,
        "A 断电 → 地板速度"
    );
    assert_eq!(
        production_speed_permille(&p[&1], &r),
        POWER_SUFFICIENT_PERMILLE,
        "B 充足不受 A 断电影响（生产速度各按各的）"
    );

    // 资金按席位各自记账：结算纯读，不碰玩家表。
    assert_eq!(w.players[&0].funds, 100, "A 的资金只归 A");
    assert_eq!(w.players[&1].funds, 999, "B 的资金只归 B");
}

// ===========================================================================
// 预审修正 ②：惩罚下限入规则集哈希 + 从规则表读下限
// ===========================================================================

/// 设计「惩罚档位与下限值参与规则集哈希」：扰动 `low_power_floor_permille`
/// → `ruleset_hash` 必变（与 Task 8 的 scale 差分测试同款）；下限是**数据**不是
/// 常量——`floor = 400` 时断电降档钳到 400 而非 250。
#[test]
fn test_low_power_floor_ruleset_data_and_hash() {
    let r = rules();
    let h0 = r.hash();
    assert_eq!(h0, r.hash(), "同规则集必须同哈希");
    assert_eq!(r.low_power_floor_permille, 250, "first.toml 显式下限 = 250");

    // 扰动 → ruleset_hash 必变（规则破坏性变更防静默漂移）。
    let mut r2 = rules();
    r2.low_power_floor_permille += 1;
    assert_ne!(r2.hash(), h0, "low_power_floor_permille 必须计入 ruleset_hash");

    // floor = 400：断电降档钳到 400 而非 250（证明读的是数据不是常量）。
    let mut r400 = rules();
    r400.low_power_floor_permille = 400;
    assert_ne!(r400.hash(), h0, "floor 改值同样改 ruleset_hash");
    let blackout = PowerState { supply: 0, demand: 50 };
    assert_eq!(
        production_speed_permille(&blackout, &r400),
        400,
        "完全断电钳到数据下限 400（非常量 250）"
    );
    assert_eq!(
        production_speed_permille(&blackout, &r),
        250,
        "默认规则表下限 250"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 10, demand: 100 }, &r400),
        400,
        "部分缺电（raw = 100‰）同样钳到数据下限 400"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 100, demand: 100 }, &r400),
        1000,
        "充足档不受下限影响"
    );
}

/// 决议 ⑤（Task 11 审查 Minor 顺带授权）：`from_toml` 校验
/// `low_power_floor_permille ∈ 1..=1000`，越界**拒载**——防 `floor ≤ 0` 击穿
/// 「非零下限」硬约束（下限 > 1000 无惩罚意义同样拒载）。
#[test]
fn test_low_power_floor_out_of_range_rejected() {
    // 越界拒载（0 / 负值 / > 1000）；边界 1 与 1000 合法。
    const G: &str = "build_radius = 8\nmax_queue_per_category = 100\nproduction_rate_permille = 4000\n";
    for (text, ok) in [
        ("low_power_floor_permille = 0\n", false),
        ("low_power_floor_permille = -250\n", false),
        ("low_power_floor_permille = 1001\n", false),
        ("low_power_floor_permille = 1\n", true),
        ("low_power_floor_permille = 1000\n", true),
    ] {
        match Ruleset::from_toml(&format!("{G}{text}")) {
            Ok(_) => assert!(ok, "越界下限必须拒载: {text:?}"),
            Err(e) => assert!(!ok, "合法下限不得拒载: {text:?} ({e})"),
        }
    }
}

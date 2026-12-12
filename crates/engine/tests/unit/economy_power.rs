//! 规约 M1-UNIT power 1/3 + 附录用例 5/6/7：电力最小闭环（Task 11）。
//!
//! 用例（规约「economy_power.rs 电力硬约束」）：
//! 1. `test_power_building_under_construction_no_consume_no_provide`：
//!    在建电厂**不计供电、不计耗电**；建成后**当 tick 结算不追补**、
//!    **下一个 tick 结算**才计入供电（附录用例 7 的「建成下一 tick 起计入」）。
//! 2. `test_low_power_non_zero_floor`：严重缺电生产降速但**不归零**（下限 250‰
//!    = 1/4）；断电仍可以 1/4 速造电厂自救（附录用例 6）；**含建筑生产同罚**
//!    （建筑生产与单位生产消费同一 `production_speed_permille`，同一地板值）。
//! 3. `test_power_settle_before_tick_step`：电力供需结算发生在 tick 步进
//!    **之前**——结算读 tick 开始时的实体集合快照、步进中完成的建筑不追补
//!    当 tick 结算、下一 tick 结算生效；`Engine::step` 每 tick 结算一次。
//!
//! 结算口径（决议 2）：「建成下一 tick 计入」= **状态判定**的天然时序——结算
//! 发生在模拟步进前（`step()` 阶段②），施工完成发生在模拟步进阶段（③），
//! 当 tick 结算已定格、下一 tick 的结算自然生效（无需完成时间戳）。
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`，时间只用逻辑 tick。

use std::collections::BTreeMap;

use engine::{
    complete_construction, hash_state, production_speed_permille, settle_power, DeployState, Engine,
    EngineConfig, Entity, EntityId, Fixed, ItemId, MapState, MoveIntegrator, PlayerId, PowerState,
    RngState, Ruleset, WorldState, COORD_SCALE, PRODUCTION_SPEED_FLOOR_PERMILLE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;

/// 数据表电力口径（钉死 first.toml 的 power 值；改动 = 规则破坏性变更）。
const PLANT_POWER: i64 = 100;
const REFINERY_POWER: i64 = -50;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应加载")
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
        deploy,
        miner: None,
    }
}

/// 在建态夹具（「建造中」谓词的被测表示 = `DeployState::BuildingUnderConstruction`；
/// `from_item` = 自身条目（无来源 MCV，与电力判定无关））。
fn building_under_construction(from_item: ItemId) -> Option<DeployState> {
    Some(DeployState::BuildingUnderConstruction { progress: 0, from_item })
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
        entities: ents,
        map: MapState { cells: Vec::new(), ore_amounts: BTreeMap::new() },
    }
}

// ===========================================================================
// 规约 M1-UNIT power 1/3：在建实体不计供需；建成下一 tick 才计入供电
// ===========================================================================

/// 在建电厂**不计供电**、在建建筑**不计耗电**（自救链条硬约束：造电厂这个
/// 动作本身不被断电封路）；已建实体按条目 `power` 合计（正 = 供电、负 = 耗电，
/// **全局合计**——结算口径为整个世界的供需）；建成后**当 tick 结算不追补**、
/// **下一个 tick 结算**才计入（附录用例 7）。
#[test]
fn test_power_building_under_construction_no_consume_no_provide() {
    let r = rules();
    // 实体：已建电厂 ×2（分属两席位 → 结算为全局合计）、已建精炼 ×1、
    // 在建电厂 ×1（不计供电）、在建精炼 ×1（不计耗电）。
    let mut w = world(vec![
        ent(1, 0, POWER_PLANT, 0, 0, None),
        ent(2, 1, POWER_PLANT, 4, 0, None),
        ent(3, 0, REFINERY, 8, 0, None),
        ent(4, 0, POWER_PLANT, 0, 4, building_under_construction(POWER_PLANT)),
        ent(5, 0, REFINERY, 4, 4, building_under_construction(REFINERY)),
    ]);

    // tick N 步进前结算：在建电厂不计供电（否则 supply = 300）、
    // 在建精炼不计耗电（否则 demand = 100）。
    let tick_n = settle_power(&mut w, &r);
    assert_eq!(
        tick_n,
        PowerState { supply: 2 * PLANT_POWER, demand: REFINERY_POWER.abs() },
        "在建电厂不计供电、在建建筑不计耗电；已建按条目 power 合计（全局）"
    );

    // 施工完成（真实时序：模拟步进阶段推进施工）。
    complete_construction(&mut w, 4).expect("在建电厂 → 完成");
    complete_construction(&mut w, 5).expect("在建精炼 → 完成");

    // 结算发生在步进**之前**：tick N 的结算已定格——完成当 tick **不追补**
    // （「下 tick 生效」确定性口径，不得同 tick 追补）。
    assert_eq!(
        tick_n,
        PowerState { supply: 2 * PLANT_POWER, demand: REFINERY_POWER.abs() },
        "完成当 tick 的既有结算结果不得被步进中的完成改写（不追补）"
    );

    // 下一 tick 的结算：完成的电厂计入供电（+100）、完成的精炼计入耗电（+50）。
    w.tick += 1;
    let tick_n1 = settle_power(&mut w, &r);
    assert_eq!(
        tick_n1,
        PowerState {
            supply: 3 * PLANT_POWER,
            demand: 2 * REFINERY_POWER.abs(),
        },
        "建成自下一 tick 的结算起计入供给/需求"
    );
}

// ===========================================================================
// 规约 M1-UNIT power 2/3 + 附录用例 6：低电非零下限（含建筑生产同罚）
// ===========================================================================

/// 严重缺电生产速度下降但**不降到 0**（下限 250‰ = 1/4）：充足 1000‰、
/// 不足按 `supply * 1000 / demand`（trunc）降档、clamp 到 [250, 1000]；
/// 断电自救场景（在建电厂不计供电 → 全断电）建筑生产走同一地板值——
/// **含建筑生产同罚**（电厂自身建造与单位生产消费同一 `production_speed_permille`），
/// 永远能慢慢造出电厂自救，不产生「断电即慢性死亡」软死局。
#[test]
fn test_low_power_non_zero_floor() {
    let r = rules();
    // 档位表（权威千分比整数，禁浮点）。
    assert_eq!(
        production_speed_permille(&PowerState { supply: 100, demand: 100 }),
        1000,
        "恰好持平 = 充足"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 250, demand: 100 }),
        1000,
        "供给富余 = 充足"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 0, demand: 0 }),
        1000,
        "无需求 = 充足"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 50, demand: 100 }),
        500,
        "缺一半 → 500‰"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 500, demand: 1500 }),
        333,
        "降档按 trunc 截断（500000/1500 = 333.3 → 333，非四舍五入）"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 25, demand: 100 }),
        250,
        "恰在下限"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 10, demand: 100 }),
        250,
        "严重缺电 clamp 到下限（不按 100‰ 继续跌）"
    );
    assert_eq!(
        production_speed_permille(&PowerState { supply: 0, demand: 50 }),
        250,
        "完全断电非零下限"
    );

    // 下限常量口径：250‰ = 1/4（规约/设计写死值），且恒非零。
    assert_eq!(PRODUCTION_SPEED_FLOOR_PERMILLE, 250, "下限 = 1/4（写死值）");
    assert!(PRODUCTION_SPEED_FLOOR_PERMILLE > 0, "非零下限——断电不归零");
    assert!(
        production_speed_permille(&PowerState { supply: 0, demand: i64::MAX }) > 0,
        "极端缺口也不归零（自救链条闭合）"
    );
    assert!(
        production_speed_permille(&PowerState { supply: -1, demand: i64::MAX })
            >= PRODUCTION_SPEED_FLOOR_PERMILLE,
        "异常输入也钳在下限之上（饱和口径）"
    );

    // 断电自救（附录用例 6/7）：在建电厂（不计供电）+ 已建精炼（耗电 50）
    // → 全断电；生产速度走 250‰ 下限——**建筑生产（电厂自身建造）同罚但不停**。
    let mut w = world(vec![
        ent(1, 0, POWER_PLANT, 0, 0, building_under_construction(POWER_PLANT)),
        ent(2, 0, REFINERY, 4, 0, None),
    ]);
    let p = settle_power(&mut w, &r);
    assert_eq!(
        p,
        PowerState { supply: 0, demand: REFINERY_POWER.abs() },
        "在建电厂不计供电 → 断电场景"
    );
    let speed = production_speed_permille(&p);
    assert_eq!(
        speed, PRODUCTION_SPEED_FLOOR_PERMILLE,
        "断电时建筑生产（电厂自身建造）消费同一地板值——含建筑生产同罚"
    );
    assert!(speed > 0, "生产减速但不停 → 断电方永远能慢慢造出电厂自救");
}

// ===========================================================================
// 规约 M1-UNIT power 3/3：电力供需结算发生在 tick 步进之前
// ===========================================================================

/// 结算时点（设计写死）：供需每 tick 在模拟步进**之前**结算，基于该 tick
/// 开始时的实体集合——① 结算纯读不改世界；② 步进中完成的建筑**不追补**
/// 当 tick 已定格的结算结果；③ 下一 tick 结算才生效（决议 2 的天然时序口径，
/// 无需完成时间戳）；④ `Engine::step` 阶段②每 tick 调用结算一次。
#[test]
fn test_power_settle_before_tick_step() {
    let r = rules();
    // 起点：已建精炼（耗电 50）+ 在建电厂（不计供电）。
    let mut w = world(vec![
        ent(1, 0, REFINERY, 0, 0, None),
        ent(2, 0, POWER_PLANT, 4, 0, building_under_construction(POWER_PLANT)),
    ]);

    // ① 步进前结算：读 **tick 开始时**的实体集合快照；纯读不改世界状态。
    let h = hash_state(&w);
    let tick_n = settle_power(&mut w, &r);
    assert_eq!(
        tick_n,
        PowerState { supply: 0, demand: REFINERY_POWER.abs() },
        "结算读 tick 开始时快照（在建电厂不计供电）"
    );
    assert_eq!(hash_state(&w), h, "结算纯读，不改权威状态（不入哈希的派生态）");

    // ② 模拟步进阶段：施工完成 + tick 推进（真实 `step()` 中施工完成由生产
    //    系统在步进阶段推进）。
    complete_construction(&mut w, 2).expect("在建电厂 → 完成");
    w.tick += 1;

    // 结算发生在步进**之前**：tick N 的结算已定格——完成当 tick 供给不计。
    assert_eq!(
        tick_n.supply, 0,
        "完成当 tick 供给不计（结算在步进前已定格，不追补）"
    );

    // ③ 下一 tick 步进前结算：完成的电厂计入供电。
    let tick_n1 = settle_power(&mut w, &r);
    assert_eq!(
        tick_n1,
        PowerState { supply: PLANT_POWER, demand: REFINERY_POWER.abs() },
        "下一 tick 结算计入供电"
    );

    // ④ Engine 接线：结算只发生在 `step()` 阶段②——构造后尚未结算（None），
    //    每次 `step()` 结算一次并可观察。
    let mut e = Engine::new(
        EngineConfig::default(),
        0xDEAD_BEEF_CAFE_F00D,
        MapState { cells: vec![0; 16], ore_amounts: BTreeMap::new() },
        Ruleset::default(),
    )
    .expect("构造引擎不应失败");
    assert_eq!(e.power(), None, "构造后尚未结算（结算只发生在 step 阶段②）");
    e.step();
    assert_eq!(
        e.power(),
        Some(PowerState { supply: 0, demand: 0 }),
        "step() 必在步进前完成结算并刷新缓存"
    );
    e.step();
    assert_eq!(
        e.power(),
        Some(PowerState { supply: 0, demand: 0 }),
        "每 tick 结算一次"
    );
}

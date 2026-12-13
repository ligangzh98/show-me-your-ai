//! 规约 rout 1/4 + 附录用例 1：击溃判定（`has_build_means`，Task 16）。
//!
//! 判定口径（设计写死的操作性定义）：`has_build_means(world, rules, player) == false`
//! 当且仅当**同时**满足——
//!
//! 1. 场上没有**建造厂**（含在建）：`build_method() == Some(Conyard)` 且 deploy 为
//!    `BuildingUnderConstruction` / `BuildingComplete`；
//! 2. 没有**可机动基地车**：`build_method() == Some(DeployableFactory)` 且 deploy 为
//!    `McvMobile`；
//! 3. 所有生产队列（席位 × 类别全查）中没有产出「建造手段类」（
//!    `build_method().is_some()`）的条目；
//! 4. 按数据表 + 能力集合不存在其它重建路径（v1 数据禁产第二基地车，
//!    队列检查即覆盖）。
//!
//! **不否决**：`pending_placement`（已完成未放置普通建筑——非建造手段）、
//! 残兵/矿车/资金/电力（存活单位绝不阻止 rout）。
//!
//! 判定与数据校验**共用同一枚举**（[`engine::BuildMethod`]，经 `ItemDef::build_method()`），
//! 本文件断言的分类口径不得另立。
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`/`VecDeque`，时间只用逻辑量。

use std::collections::{BTreeMap, VecDeque};

use engine::{
    apply_cancel_deploy, apply_deploy, has_build_means, initial_miner_state, DeployState, Entity,
    EntityId, Fixed, ItemCategory, ItemId, MapData, MapState, MoveIntegrator, PlayerId, PlayerState,
    QueueEntry, RngState, Ruleset, WorldState, COORD_SCALE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;
const MINER: ItemId = 5;
const BARRACKS: ItemId = 6;
const WAR_FACTORY: ItemId = 7;
const INFANTRY: ItemId = 8;
const VEHICLE: ItemId = 9;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 全可走/可建的小地图（部署放置校验用）。
fn blank_map(w: u32, h: u32) -> MapData {
    let n = (w * h) as usize;
    MapData { w, h, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
}

/// 实体构造（`pos` = 占地矩形左上角格；部署态显式传入）。
/// 矿车态按不变量随条目建立（`Some(_)` ⟺ `mine_ore` 能力）。
fn ent(
    id: EntityId,
    owner: PlayerId,
    kind: ItemId,
    gx: i64,
    gy: i64,
    hp: i64,
    deploy: Option<DeployState>,
) -> Entity {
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
        deploy,
        miner: None,
    }
}

/// 可机动 MCV（建造手段）。
fn mcv(id: EntityId, owner: PlayerId, gx: i64, gy: i64, hp: i64) -> Entity {
    ent(id, owner, MCV, gx, gy, hp, Some(DeployState::McvMobile))
}

/// 完成建造厂（建造手段）。
fn conyard_complete(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, CONYARD, gx, gy, 1_500, Some(DeployState::BuildingComplete { from_item: CONYARD }))
}

/// 矿车（非建造手段；矿车态随条目建立）。
fn miner(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    let mut e = ent(id, owner, MINER, gx, gy, 600, None);
    e.miner = initial_miner_state(&rules().items[&MINER]);
    e
}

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
        map: MapState { w: 0, h: 0, cells: Vec::new(), ore_amounts: BTreeMap::new() },
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

// ===========================================================================
// 否决项 ①：建造厂（含在建）—— 规约 rout 1/4
// ===========================================================================

/// 规约 M2-UNIT rout 1/4-①：**在建**建造厂存在 → 否决 rout（不满足击溃条件）。
/// 「建造厂（在建）」恒为建造手段（含在建），与「未放置建筑」互斥、不得误并。
#[test]
fn test_rout_check_includes_under_construction_factory() {
    let map = blank_map(16, 16);
    let r = rules();

    // 真实状态机走边 1：可机动 MCV --部署--> 建造厂（在建）。
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("可机动 MCV 部署应生效");
    assert!(
        matches!(w.entities[&1].deploy, Some(DeployState::BuildingUnderConstruction { .. })),
        "前提：实体应为建造厂（在建）"
    );
    assert!(
        has_build_means(&w, &r, 0),
        "在建建造厂在场 → 否决 rout（建造手段含在建）"
    );

    // 取消回可机动基地车**不产生免死增量**：实体还在即否决，与 deploy 抖动无关
    // （设计「反复部署/取消不产生免死」——不存在靠抖动规避击溃的窗口）。
    apply_cancel_deploy(&mut w, &r, 1).expect("在建态可取消");
    assert!(
        matches!(w.entities[&1].deploy, Some(DeployState::McvMobile)),
        "前提：取消后应回可机动基地车"
    );
    assert!(
        has_build_means(&w, &r, 0),
        "取消后回可机动基地车：实体还在即否决（免死增量不存在）"
    );

    // 完成态建造厂同否决（转移表两态都是建造厂）。
    let w2 = world(vec![conyard_complete(1, 0, 4, 4)]);
    assert!(has_build_means(&w2, &r, 0), "完成建造厂在场 → 否决 rout");
}

// ===========================================================================
// 击溃成立：三者皆无 —— 规约 rout 2/4
// ===========================================================================

/// 规约 M2-UNIT rout 2/4-②：无建造厂（在建/完成）、无可机动基地车、队列无
/// 产出建造手段类条目 → `has_build_means == false`（击溃条件成立）。
#[test]
fn test_rout_no_factory_no_mcv_no_queue_trigger_rout() {
    let r = rules();
    let w = world(Vec::new());
    assert!(
        !has_build_means(&w, &r, 0),
        "无建造厂/无可机动基地车/无队列重建路径 → 击溃成立"
    );
}

// ===========================================================================
// 残兵/矿车/资金不否决 —— 规约 rout 3/4
// ===========================================================================

/// 规约 M2-UNIT rout 3/4-③：击溃条件成立但场上仍有大量矿车/步兵/普通建筑/
/// 巨款 → **仍触发 rout**（存活单位绝不阻止击溃；电力同理不进判定）。
#[test]
fn test_rout_surviving_units_do_not_prevent_rout() {
    let r = rules();
    let mut w = world(vec![
        // 残兵满场：矿车 ×4、步兵 ×6。
        miner(1, 0, 2, 2),
        miner(2, 0, 3, 2),
        miner(3, 0, 4, 2),
        miner(4, 0, 5, 2),
        ent(5, 0, INFANTRY, 2, 4, 125, None),
        ent(6, 0, INFANTRY, 3, 4, 125, None),
        ent(7, 0, INFANTRY, 4, 4, 125, None),
        ent(8, 0, INFANTRY, 5, 4, 125, None),
        ent(9, 0, INFANTRY, 6, 4, 125, None),
        ent(10, 0, INFANTRY, 7, 4, 125, None),
        // 普通建筑在场（兵营/车厂/精炼/电厂——都不是建造手段）。
        ent(11, 0, BARRACKS, 2, 6, 500, None),
        ent(12, 0, WAR_FACTORY, 5, 6, 800, None),
        ent(13, 0, REFINERY, 8, 6, 900, None),
        ent(14, 0, POWER_PLANT, 11, 6, 400, None),
    ]);
    w.players.insert(0, PlayerState { funds: 999_999 });
    assert!(
        !has_build_means(&w, &r, 0),
        "残兵/矿车/普通建筑/资金/电力绝不否决 rout（存活单位不阻止击溃）"
    );
}

// ===========================================================================
// 未放置建筑不否决 —— 附录用例 1
// ===========================================================================

/// 附录用例 1：`pending_placement`（已完成但**未放置**的普通建筑）**不否决 rout**。
/// 此条仅指队列产出的普通建筑（兵营/车厂/防御等——从未是建造手段）；
/// 建造厂由 MCV 部署而来只有「在建 → 完成」两态、**恒为建造手段**（含在建），
/// 从不进 `pending_placement`——两规则互斥不重叠。
#[test]
fn test_unplaced_completed_building_does_not_veto_rout() {
    let r = rules();
    let mut w = world(Vec::new());
    w.pending_placement.push((0, BARRACKS));
    w.pending_placement.push((0, WAR_FACTORY));
    w.pending_placement.push((0, POWER_PLANT));
    assert!(
        !has_build_means(&w, &r, 0),
        "pending_placement（已完成未放置普通建筑）不是建造手段，不否决 rout"
    );
}

// ===========================================================================
// 否决项 ③：队列中的建造手段类条目（席位 × 类别全查）
// ===========================================================================

/// 队列中有产出「建造手段类」的条目 → 否决 rout。
/// 数据校验（Task 13）禁产第二基地车，但击溃判定必须**独立正确**：
/// 队列检查是「数据仍有重建路径」的操作性口径，不能依赖入队侧拦截。
#[test]
fn test_rout_queue_build_method_entry_vetoes() {
    let r = rules();

    // 载具队列第 2 位排 MCV（非队首亦算——全队列扫描）。
    let mut w = world(Vec::new());
    w.queues.insert(
        (0, ItemCategory::Vehicle),
        VecDeque::from([
            QueueEntry { item: VEHICLE, progress: 0, total: 1000, paid: 0 },
            QueueEntry { item: MCV, progress: 0, total: 1000, paid: 0 },
        ]),
    );
    assert!(
        has_build_means(&w, &r, 0),
        "队列含建造手段类条目（非队首亦算）→ 否决 rout"
    );

    // 建筑队列排建造厂条目同样否决（席位 × 类别队列全查）。
    let mut w2 = world(Vec::new());
    w2.queues.insert(
        (0, ItemCategory::Building),
        VecDeque::from([QueueEntry { item: CONYARD, progress: 500, total: 1000, paid: 0 }]),
    );
    assert!(has_build_means(&w2, &r, 0), "建筑队列中的建造厂条目同样否决（类别队列全查）");

    // 对照：普通条目队列不否决。
    let mut w3 = world(Vec::new());
    w3.queues.insert(
        (0, ItemCategory::Infantry),
        VecDeque::from([QueueEntry { item: INFANTRY, progress: 300, total: 1000, paid: 0 }]),
    );
    w3.queues.insert(
        (0, ItemCategory::Vehicle),
        VecDeque::from([QueueEntry { item: VEHICLE, progress: 0, total: 1000, paid: 0 }]),
    );
    assert!(!has_build_means(&w3, &r, 0), "普通生产队列不否决 rout");
}

// ===========================================================================
// 跨席位隔离
// ===========================================================================

/// 席位 × 判定隔离：A 空虚 B 完好 → A 击溃成立、B 否决，实体与队列都不得串席。
#[test]
fn test_rout_judgement_isolated_per_seat() {
    let r = rules();
    let w = world(vec![
        mcv(1, 0, 2, 2, 1_000),
        conyard_complete(2, 1, 8, 8),
        ent(3, 1, INFANTRY, 9, 10, 125, None),
    ]);
    assert!(has_build_means(&w, &r, 0) && has_build_means(&w, &r, 1), "双方各有建造手段");

    // 席位 0 的 MCV 被击毁（移除即消失、不生成 MCV）：A 建造手段尽失、B 完好。
    let mut w2 = w.clone();
    w2.entities.remove(&1);
    assert!(!has_build_means(&w2, &r, 0), "席位 0 建造手段尽失 → rout 成立");
    assert!(has_build_means(&w2, &r, 1), "席位 1 完好不受影响（跨席位隔离）");

    // 席位 1 的队列不救席位 0（队列按键玩家过滤）。
    w2.queues.insert(
        (1, ItemCategory::Vehicle),
        VecDeque::from([QueueEntry { item: MCV, progress: 0, total: 1000, paid: 0 }]),
    );
    assert!(!has_build_means(&w2, &r, 0), "他席位队列不救本席位");
    assert!(has_build_means(&w2, &r, 1), "本席位队列只计入本席位");
}

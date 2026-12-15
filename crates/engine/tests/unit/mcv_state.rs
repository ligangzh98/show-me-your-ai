//! 规约 M1-UNIT mcv 1/4：MCV 部署原子状态机（Task 9）。
//!
//! 严格对齐设计「部署过渡态」状态转移表（每条边一个断言组）：
//!
//! | 从 | 触发 | 到 |
//! |----|------|----|
//! | 可机动基地车 | 部署指令生效（tick 边界） | 建造厂（在建） |
//! | 建造厂（在建） | 施工进度完成 | 建造厂（完成） |
//! | 建造厂（在建） | 玩家取消（非致命中断） | 可机动基地车（带当前血量回退） |
//! | 建造厂（在建）或（完成） | 血量归零（被击毁） | 实体消失 |
//! | 建造厂（完成） | —— | 第一版无回退边 |
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`，时间只用逻辑量。

use std::collections::BTreeMap;

use engine::{
    advance_construction, apply_cancel_deploy, apply_damage, apply_deploy, can_place_ignoring,
    complete_construction, hash_state, initial_deploy_state, CmdError, DeployState, Entity,
    EntityId, Fixed, GridPos, ItemId, MapData, MapState, MoveIntegrator, OrderSummary, PlaceError,
    PlayerId, RngState, Ruleset, WorldState, COORD_SCALE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
/// 数值口径：MCV 满血 1000 < conyard 满血 1500（hp 钳制用例依赖「建造厂上限 >
/// MCV 上限」这组真实数据）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const INFANTRY: ItemId = 8;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 全可走/可建的小地图。
fn blank_map(w: u32, h: u32) -> MapData {
    let n = (w * h) as usize;
    MapData { w, h, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
}

/// 实体构造（`pos` = 占地矩形左上角格；部署态显式传入）。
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
        // 放置/部署校验与矿车态无关；该 helper 构造的皆为「其它」类实体。
        miner: None,
    }
}

/// 可机动 MCV。
fn mcv(id: EntityId, owner: PlayerId, gx: i64, gy: i64, hp: i64) -> Entity {
    ent(id, owner, MCV, gx, gy, hp, Some(DeployState::McvMobile))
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
        map: MapState::new(0, 0, Vec::new(), BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 0,
    }
}

// ===========================================================================
// 转移表边 1：可机动基地车 --部署指令生效（tick 边界）--> 建造厂（在建）
// ===========================================================================

/// 规约 M1-UNIT mcv 1/4-①：可机动 MCV 执行部署，**同一 tick 边界原子变成
/// 在建建造厂**；tick 中间不允许第三种状态。
#[test]
fn test_mcv_deploy_transition_atomically() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    assert_eq!(w.entities[&1].deploy, Some(DeployState::McvMobile), "起点：可机动 MCV");
    // 不变量建立点：`initial_deploy_state` 按建造手段类给初值（Some ⟺ build_method().is_some()）。
    assert_eq!(initial_deploy_state(MCV, &r.items[&MCV]), Some(DeployState::McvMobile));
    assert_eq!(
        initial_deploy_state(CONYARD, &r.items[&CONYARD]),
        Some(DeployState::BuildingComplete { from_item: CONYARD }),
        "直接创建的建造厂：完成态，from_item = 自身条目"
    );
    assert_eq!(initial_deploy_state(INFANTRY, &r.items[&INFANTRY]), None);
    let h_before = hash_state(&w);

    // 部署指令生效 = tick 边界的原子转移（apply_deploy 是指令应用阶段的唯一入口）。
    apply_deploy(&map, &mut w, &r, 1).expect("可机动 MCV 部署应生效");

    // 原子性：tick 边界后查状态——身份翻转与部署态同一写点生效。
    let e = &w.entities[&1];
    // 调用返回后即「建造厂（在建）」，施工进度从 0 开始——无第三种中间态：
    // 枚举结构上只有三态，观察点上只见过边的两个端点。
    // E6：BuildingUnderConstruction 新增 orig（部署前 MCV 左上角格）。
    assert_eq!(
        e.deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 0, from_item: MCV, orig: GridPos { x: 4, y: 4 } }),
        "部署生效即原子归类为建造厂（在建），progress 从 0 起、from_item 记来源 MCV 条目、orig 记原坐标"
    );
    assert_ne!(hash_state(&w), h_before, "转移必须真实改变权威状态");
    // 身份翻转（不是「MCV 套个状态」）：kind 原子换建造厂条目，血量绝对值携带。
    assert_eq!(e.kind, CONYARD, "kind 随部署翻转为建造厂条目");
    assert_eq!(e.hp, 1_000, "血量绝对值携带（1000 ≤ 建造厂上限 1500，不触发钳制）");
    assert_eq!(e.owner, 0, "归属不变");
    // 任意稳定状态实体必属三类之一（机动 MCV / 建造厂 / 其它），无「两者皆非」真空。
    assert!(matches!(e.deploy, Some(_)), "部署链实体不得落入「其它」类（None）真空");
}

/// PF3：MCV 自身占地与目标足迹重叠时，ignore=Some(自身) 可放、None 因自碰撞不可放。
#[test]
fn test_can_place_ignore_self() {
    let map = blank_map(16, 16);
    let r = rules();
    let w = world(vec![mcv(7, 0, 4, 4, 1_000)]);
    let at = GridPos { x: 4, y: 4 };
    let err = can_place_ignoring(&map, &w, &r, CONYARD, at, None).expect_err("不忽略自身应碰撞");
    assert!(matches!(err, PlaceError::Occupied { .. }), "应为 Occupied，得到 {err:?}");
    let fp = can_place_ignoring(&map, &w, &r, CONYARD, at, Some(7))
        .expect("ignore=Some(自身) 应可放置");
    assert_eq!(fp, (3, 2), "返回建造厂占地");
}

// ===========================================================================
// 转移表边 2 + 3：施工完成 / 玩家取消
// ===========================================================================

/// 规约 M1-UNIT mcv 1/4-②：在建建造厂执行玩家取消 → 变回可机动 MCV，**kind 按
/// from_item 还原**、**血量继承**；**不会销毁实体**。取消 ≠ 击毁（两条边分开）。
#[test]
fn test_under_construction_cancel_return_mobile_mcv() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");

    // 先打掉一部分血（非致命）：取消边必须继承**当前**血量，而非满血。
    assert!(!apply_damage(&mut w, &r, 1, 223), "223 伤害不应致死");
    assert_eq!(w.entities[&1].hp, 777, "伤害已生效");

    apply_cancel_deploy(&mut w, &r, 1).expect("在建可取消（非致命中断）");

    let e = &w.entities[&1];
    assert_eq!(e.deploy, Some(DeployState::McvMobile), "取消 → 回可机动 MCV");
    assert_eq!(e.kind, MCV, "kind 按 from_item 还原为来源 MCV 条目");
    assert_eq!(e.hp, 777, "取消后血量继承（显式断言：继承当前血量，非满血；777 ≤ MCV 上限不钳制）");
    assert_eq!(e.id, 1, "取消不销毁实体：同一实体原地回退");
    assert_eq!(w.entities.len(), 1, "实体数不变（不销毁、不新生成）");
}

/// hp 钳制（决议：绝对值保留、钳制到翻转后条目 `hp` 上限）：用「建造厂上限 1500 >
/// MCV 上限 1000」的真实数据走一遍——部署钳到建造厂上限、取消钳回 MCV 上限。
#[test]
fn test_hp_clamped_to_item_cap_on_flip() {
    let map = blank_map(16, 16);
    let r = rules();

    // ① 部署：hp 1600 > 建造厂上限 1500 → 钳制到 1500。
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_600)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    assert_eq!(w.entities[&1].hp, 1_500, "部署时 hp 钳制到建造厂条目上限");
    // 取消：1500 > MCV 上限 1000 → 钳回 1000；kind 同步还原。
    apply_cancel_deploy(&mut w, &r, 1).expect("在建可取消");
    let e = &w.entities[&1];
    assert_eq!((e.kind, e.deploy), (MCV, Some(DeployState::McvMobile)), "身份还原");
    assert_eq!(e.hp, 1_000, "取消时 hp = min(取消前绝对值 1500, MCV 上限 1000)");

    // ② 不超上限的绝对值原样保留（对照组）：hp 800 双向都不触发钳制。
    let mut w = world(vec![mcv(1, 0, 4, 4, 800)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    assert_eq!(w.entities[&1].hp, 800, "不超建造厂上限：绝对值保留");
    apply_cancel_deploy(&mut w, &r, 1).expect("在建可取消");
    assert_eq!(w.entities[&1].hp, 800, "不超 MCV 上限：绝对值保留");
}

/// 转移表边 2：在建 --施工进度完成--> 建造厂（完成）；进度饱和不回绕；
/// 各边的源态守卫（无自环、无越权转移）。
#[test]
fn test_construction_progress_advances_and_completes() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");

    // 施工进度推进（骨架钩子：推进量由生产系统供给，本任务只建状态与转移）。
    assert_eq!(advance_construction(&mut w, 1, 300), Ok(300), "推进应返回新进度");
    // E6：断言补充 orig 字段（部署前 (4,4)）。
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 300, from_item: MCV, orig: GridPos { x: 4, y: 4 } }),
        "进度累积进权威状态，from_item 不变"
    );
    assert_eq!(advance_construction(&mut w, 1, u32::MAX), Ok(u32::MAX), "进度饱和不回绕");
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingUnderConstruction { progress: u32::MAX, from_item: MCV, orig: GridPos { x: 4, y: 4 } })
    );

    // 边 2：施工完成 → 建造厂（完成）；from_item 随变体原样保留。
    complete_construction(&mut w, 1).expect("施工完成边应生效");
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingComplete { from_item: MCV }),
        "完成态 from_item 保留（来源 MCV 条目）"
    );

    // 源态守卫：完成态无推进/无完成边；机动态无取消自环（转移表逐边封闭）。
    assert_eq!(advance_construction(&mut w, 1, 1), Err(CmdError::WrongState { id: 1 }));
    assert_eq!(complete_construction(&mut w, 1), Err(CmdError::WrongState { id: 1 }));
    let mut w2 = world(vec![mcv(2, 0, 4, 4, 1_000)]);
    assert_eq!(apply_cancel_deploy(&mut w2, &r, 2), Err(CmdError::WrongState { id: 2 }));
}

// ===========================================================================
// 转移表边 4：在建或完成 --血量归零（被击毁）--> 实体消失
// ===========================================================================

/// 规约 M1-UNIT mcv 1/4-③：在建建造厂被击毁 → 实体直接消失，**不会产出 MCV**。
/// 取消 ≠ 击毁：不存在「被击毁后带血复活」。
#[test]
fn test_under_construction_destroyed_disappear_no_mcv() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");

    assert!(apply_damage(&mut w, &r, 1, 1_000_000), "血量归零 → 死亡");

    // 消失就是消失：实体被移除，且**不生成任何 MCV**。
    assert!(!w.entities.contains_key(&1), "被击毁实体必须消失");
    assert!(w.entities.is_empty(), "不生成 MCV：世界中不得出现任何新实体");
    assert!(
        !w.entities.values().any(|e| e.deploy == Some(DeployState::McvMobile)),
        "不存在带血复活的可机动 MCV"
    );
    // 取消与击毁是两条分开的边：被击毁的实体不可再被任何指令触达。
    assert_eq!(apply_cancel_deploy(&mut w, &r, 1), Err(CmdError::NoSuchEntity { id: 1 }));
}

// ===========================================================================
// 转移表边 5：完成态无回退边（第一版不可变回 MCV）
// ===========================================================================

/// 规约 M1-UNIT mcv 1/4-④：完成建造厂不允许回退 MCV（第一版约束）；
/// 完成态被击毁同样消失、不生成 MCV（边 4 覆盖「在建或完成」两态）。
#[test]
fn test_complete_building_no_revert_to_mcv() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    advance_construction(&mut w, 1, 100).expect("推进应成功");
    complete_construction(&mut w, 1).expect("施工完成边应生效");
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingComplete { from_item: MCV }),
        "完成态 from_item 保留"
    );

    // 无回退边：对完成态取消/重复部署一律拒绝，状态不变。
    assert_eq!(apply_cancel_deploy(&mut w, &r, 1), Err(CmdError::WrongState { id: 1 }));
    assert_eq!(apply_deploy(&map, &mut w, &r, 1), Err(CmdError::WrongState { id: 1 }));
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingComplete { from_item: MCV }),
        "被拒的转移尝试不得改变状态（完成态无回退边）"
    );

    // 边 4 也覆盖完成态：被击毁 → 消失，不生成 MCV。
    assert!(apply_damage(&mut w, &r, 1, 10_000), "完成态血量归零 → 死亡");
    assert!(w.entities.is_empty(), "完成态被击毁同样消失、不生成 MCV");
}

// ===========================================================================
// 校验与原子性：失败的转移尝试整体拒绝，世界不变
// ===========================================================================

/// 部署校验（实体存在 / `DeployableFactory` 类 / 转移表源态 / 地形占地）失败
/// 一律整体拒绝：**世界哈希不变**（tick 边界原子性——不存在半完成的转移）。
#[test]
fn test_deploy_validation_rejects_and_leaves_world_unchanged() {
    let mut map = blank_map(16, 16);
    let r = rules();

    // ① 实体不存在。
    let mut w = world(vec![]);
    assert_eq!(apply_deploy(&map, &mut w, &r, 9), Err(CmdError::NoSuchEntity { id: 9 }));

    // ② 非 `BuildMethod::DeployableFactory` 类（步兵）→ 无部署边。
    let mut w = world(vec![ent(1, 0, INFANTRY, 4, 4, 100, None)]);
    assert_eq!(apply_deploy(&map, &mut w, &r, 1), Err(CmdError::NotDeployable { id: 1 }));

    // ③ 地形不可建 → 放置校验拒绝（按翻转后的建造厂条目 3×2 footprint 校验，
    //    (4,4) 格在其占地内）；失败原子：世界哈希逐字节不变。
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    map.build[(4 * 16 + 4) as usize] = 0; // (4,4) 格不可建（建造厂 3×2 占地含该格）
    let h_before = hash_state(&w);
    let res = apply_deploy(&map, &mut w, &r, 1);
    assert!(
        matches!(res, Err(CmdError::Placement(PlaceError::BlockedCell { .. }))),
        "压不可建格必须拒绝: {res:?}"
    );
    assert_eq!(hash_state(&w), h_before, "失败的转移尝试必须整体拒绝：世界不变");
    assert_eq!(w.entities[&1].deploy, Some(DeployState::McvMobile), "仍为可机动 MCV");
    map.build[(4 * 16 + 4) as usize] = 1;

    // ④ 转移表源态：在建态无第二次部署边（不产生第二个在建态/不重置进度）。
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    advance_construction(&mut w, 1, 50).expect("推进应成功");
    let h_before = hash_state(&w);
    assert_eq!(apply_deploy(&map, &mut w, &r, 1), Err(CmdError::WrongState { id: 1 }));
    assert_eq!(hash_state(&w), h_before, "被拒的重复部署不得改变进度/状态");
}

// ===========================================================================
// 哈希扰动：DeployState 载荷（progress / from_item）各扰动一次哈希必变
// =========================================================================

/// 权威字段全覆盖纪律：`DeployState` 的 `progress`、`from_item` 各扰动一次，
/// 状态哈希必须变化（编码单射；枚举形状变更随字段更新）。
#[test]
fn test_hash_tracks_progress_and_from_item() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    advance_construction(&mut w, 1, 300).expect("推进应成功");
    let h0 = hash_state(&w);

    // 扰动 progress → 哈希必变。
    let mut w1 = w.clone();
    match &mut w1.entities.get_mut(&1).unwrap().deploy {
        Some(DeployState::BuildingUnderConstruction { progress, .. }) => *progress += 1,
        other => panic!("部署后应为在建态: {other:?}"),
    }
    assert_ne!(hash_state(&w1), h0, "progress 必须进哈希");

    // 扰动 from_item → 哈希必变。
    let mut w2 = w.clone();
    match &mut w2.entities.get_mut(&1).unwrap().deploy {
        Some(DeployState::BuildingUnderConstruction { from_item, .. }) => *from_item = CONYARD,
        other => panic!("部署后应为在建态: {other:?}"),
    }
    assert_ne!(hash_state(&w2), h0, "from_item 必须进哈希");
}

// ===========================================================================
// 施工驱动（裁定）：每 tick +1、达 build_time 转「完成」（tick_construction）
// ===========================================================================

/// 施工驱动（裁定）：[`engine::tick_construction`] 每 tick `progress + 1`（饱和）、
/// 达条目 `build_time` 触发「施工进度完成」——逐 tick 前进断言 + **完成边界断言**
/// （恰 `build_time` tick）+ 完成态静止（完成态无回退边）+ `from_item` 原样保留
/// + 非部署链实体零触碰。
#[test]
fn test_tick_construction_completes_at_build_time() {
    let r = rules();
    let map = blank_map(8, 8);
    let mut w = world(vec![mcv(1, 0, 1, 1, 1_000), ent(2, 0, INFANTRY, 6, 6, 125, None)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    let build_time = r.items[&CONYARD].build_time;
    assert_eq!(build_time, 100, "first.toml 建造厂施工时长钉死 100 tick");
    let inf0 = w.entities[&2].clone();

    // 逐 tick 前进：每 tick 恰 +1；前 build_time-1 个 tick 必须仍在建。
    for t in 1..build_time {
        engine::tick_construction(&mut w, &r);
        match w.entities[&1].deploy {
            Some(DeployState::BuildingUnderConstruction { progress, from_item, orig: _ }) => {
                assert_eq!(progress, t as u32, "每 tick 恰 +1（第 {t} tick）");
                assert_eq!(from_item, MCV, "from_item 全程保留来源 MCV");
            }
            other => panic!("第 {t} tick 必须仍在建: {other:?}"),
        }
        assert_eq!(w.entities[&2], inf0, "非部署链实体零触碰");
    }

    // 完成边界：第 build_time 个 tick 触发「施工进度完成」。
    engine::tick_construction(&mut w, &r);
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingComplete { from_item: MCV }),
        "恰 build_time tick 后变「建造厂（完成）」，from_item 原样保留"
    );

    // 完成态静止：施工驱动只动在建态（完成态无回退边、进度不回绕）。
    let h = hash_state(&w);
    for _ in 0..5 {
        engine::tick_construction(&mut w, &r);
    }
    assert_eq!(hash_state(&w), h, "完成态无转移（施工驱动只动在建态）");
}


// ===========================================================================
// E6（审查 B15）：部署清移动态、取消部署还原原坐标、orig 入哈希
// ===========================================================================

/// 当前有 move_target / attack_target / order / 积分进度时部署 → 全部清空。
#[test]
fn test_deploy_clears_motion_fields() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    {
        let e = w.entities.get_mut(&1).unwrap();
        e.move_target = Some(GridPos { x: 9, y: 9 });
        e.attack_target = Some(2);
        e.auto_attack = true;
        e.order = Some(OrderSummary::Move { to: GridPos { x: 9, y: 9 } });
        e.move_int.path_param = 3;
        e.move_int.remainder = Fixed(77);
    }
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    let e = &w.entities[&1];
    assert_eq!(e.move_target, None, "清 move_target");
    assert_eq!(e.attack_target, None, "清 attack_target");
    assert_eq!(e.order, None, "清 order");
    assert_eq!(e.move_int.path_param, 0, "清 path_param");
    assert_eq!(e.move_int.remainder, Fixed(0), "清 remainder");
    assert!(!e.auto_attack, "清 auto_attack");
}

/// 在会触发 deploy_anchor 偏移的位置部署（地图右侧向左居中），取消还原原位。
#[test]
fn test_cancel_deploy_restores_original_cell() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 12, 4, 1_000)]);
    let orig = GridPos { x: 12, y: 4 };
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    let deployed_pos = (w.entities[&1].pos_x, w.entities[&1].pos_y);
    assert_ne!(deployed_pos, (Fixed(12 * COORD_SCALE), Fixed(4 * COORD_SCALE)), "偏移生效");
    assert_eq!(
        w.entities[&1].deploy,
        Some(DeployState::BuildingUnderConstruction { progress: 0, from_item: MCV, orig }),
        "orig 记录部署前左上角格"
    );
    apply_cancel_deploy(&mut w, &r, 1).expect("在建可取消");
    let e = &w.entities[&1];
    assert_eq!((e.pos_x, e.pos_y), (Fixed(orig.x as i64 * COORD_SCALE), Fixed(orig.y as i64 * COORD_SCALE)), "取消还原原坐标");
    assert_eq!(e.deploy, Some(DeployState::McvMobile));
    assert_eq!(e.move_target, None, "取消后不保留旧移动目标");
}

/// DeployState::BuildingUnderConstruction.orig 参与状态哈希。
#[test]
fn test_deploy_state_orig_in_hash() {
    let map = blank_map(16, 16);
    let r = rules();
    let mut w = world(vec![mcv(1, 0, 4, 4, 1_000)]);
    apply_deploy(&map, &mut w, &r, 1).expect("部署应生效");
    let h0 = hash_state(&w);
    let mut w2 = w.clone();
    match &mut w2.entities.get_mut(&1).unwrap().deploy {
        Some(DeployState::BuildingUnderConstruction { orig, .. }) => orig.x += 1,
        other => panic!("应为在建态: {other:?}"),
    }
    assert_ne!(hash_state(&w2), h0, "orig 必须进哈希");
}

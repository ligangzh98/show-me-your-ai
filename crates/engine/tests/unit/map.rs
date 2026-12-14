//! 规约 M1-UNIT map：地图加载校验、建筑放置碰撞、规则数据表与 `ruleset_hash`（Task 8）。
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTreeMap`，时间只用逻辑量。

use std::collections::BTreeMap;

use engine::{
    can_place, validate_map, BuildMethod, Engine, EngineConfig, Entity, Fixed, GridPos,
    InitialEntity, InitError, ItemId, MapData, MapError, MapState, MoveIntegrator, PlaceError,
    PlayerId, RngState, Ruleset, WorldState, COORD_SCALE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");
const DUEL_64_TOML: &str = include_str!("../../../../data/maps/duel_64.toml");
const FIELD_96_TOML: &str = include_str!("../../../../data/maps/field_96.toml");

/// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const INFANTRY: ItemId = 8;

/// field_96：96×96 大图（比 duel_64 更大更细）必须能加载、通过校验、矿量够打一局。
#[test]
fn test_field_96_map_loads_and_validates() {
    let m = MapData::from_toml(FIELD_96_TOML).expect("field_96 应可加载");
    assert_eq!((m.w, m.h), (96, 96), "96×96");
    validate_map(&m, &rules()).expect("field_96 应通过开局校验");
    let ore: u64 = m.ore.iter().map(|&v| u64::from(v)).sum();
    assert!(ore >= 800_000, "矿量须支撑一局（实际 {ore}）");
    let walkable = m.walk.iter().filter(|v| **v != 0).count();
    assert!(walkable > 5_000, "可走格数（实际 {walkable}）");
    assert!(m.initial.len() == 2, "两席位各 1 MCV");
    // 初始基地必须按**占地矩形**点对称（只对称格子不够：2×2 的 MCV
    // 两家左上角也应满足 x1+w-1 + x2+w-1 = W-1）。
    let a = m.initial.iter().find(|e| e.owner == 0).expect("席位 0 初始实体");
    let b = m.initial.iter().find(|e| e.owner == 1).expect("席位 1 初始实体");
    let def = &rules().items[&a.item];
    let (fw, fh) = (def.footprint.0 as i32, def.footprint.1 as i32);
    assert_eq!(
        a.at.x + b.at.x + fw,
        m.w as i32,
        "初始基地 x 占地必须点对称（席位 0={}, 席位 1={}）",
        a.at.x, b.at.x
    );
    assert_eq!(
        a.at.y + b.at.y + fh,
        m.h as i32,
        "初始基地 y 占地必须点对称（席位 0={}, 席位 1={}）",
        a.at.y, b.at.y
    );
}

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 全可走/可建的小地图。
fn blank_map(w: u32, h: u32) -> MapData {
    let n = (w * h) as usize;
    MapData { w, h, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
}

/// 1×1 实体，格坐标 → 定点（`pos` = 占地矩形左上角格）。
fn unit(id: u64, owner: PlayerId, kind: ItemId, gx: i64, gy: i64) -> Entity {
    Entity {
        id,
        owner,
        kind,
        pos_x: Fixed(gx * COORD_SCALE),
        pos_y: Fixed(gy * COORD_SCALE),
        hp: 25_600,
        move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
        order: None,
        move_target: None,
        attack_target: None,
        attack_cooldown: 0,
        auto_attack: false,
        repairing: false,
        // 放置校验与部署态/矿车态无关；该 helper 构造的皆为「其它」类实体。
        deploy: None,
        miner: None,
    }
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
// M1-UNIT map 1/2：多格建筑放置碰撞（地形 / 已有实体）
// ===========================================================================

/// 多格建筑的**非锚点格**与地形或已有实体重叠 → 放置校验拒绝；空地 → 返回占地。
#[test]
fn test_building_placement_multi_cell_collision() {
    let r = rules();
    let fp = r.items.get(&CONYARD).expect("建造厂条目应存在").footprint;
    assert_eq!(fp, (3, 2), "本用例几何按建造厂 3×2 占地钉死");

    // 地形全开；(5,5) 站一个 1×1 步兵。
    let map = blank_map(16, 16);
    let w = world(vec![unit(1, 1, INFANTRY, 5, 5)]);

    // 锚点 (3,4) 自身空闲，但占地覆盖 (3..6)×(4..6) 含 (5,5) → 与实体碰撞。
    let err = can_place(&map, &w, &r, CONYARD, GridPos { x: 3, y: 4 })
        .expect_err("多格占地压到已有实体必须拒绝");
    assert!(matches!(err, PlaceError::Occupied { .. }), "应为 Occupied，得到 {err:?}");

    // 非锚点格 (12,11) 不可建 → 拒绝（锚点 (10,10) 自身可建）。
    let mut map2 = blank_map(16, 16);
    map2.build[(11 * 16 + 12) as usize] = 0;
    let w2 = world(Vec::new());
    let err = can_place(&map2, &w2, &r, CONYARD, GridPos { x: 10, y: 10 })
        .expect_err("多格占地压到不可建格必须拒绝");
    assert!(matches!(err, PlaceError::BlockedCell { .. }), "应为 BlockedCell，得到 {err:?}");

    // 空地整块覆盖合法 → Ok 且返回条目占地（供放置预览用）。
    let got = can_place(&map, &w2, &r, CONYARD, GridPos { x: 0, y: 0 })
        .expect("空地放置应合法");
    assert_eq!(got, fp, "can_place 应返回该条目占地");
}

// ===========================================================================
// M1-UNIT map 2/2：初始实体校验——每席位建造手段类 ≤ 1（禁第二基地）
// ===========================================================================
//
// 策略：初始允许「1 MCV」或「1 建造厂」开局二选一，但每席位建造手段类
// （`build_method().is_some()`，DeployableFactory 与 Conyard 同计）合计 ≤ 1。
// 第一版数据（data/maps/duel_64.toml）用 MCV 开局。

/// 同席位第二个建造手段类初始实体 → [`MapError::ExtraDeployableFactory`]，
/// 地图加载必须拒绝开局；每席位各 1 个（任一变体）合法。
#[test]
fn test_map_initial_entity_validation_no_extra_deployable_factory() {
    let r = rules();
    let mut map = blank_map(16, 16);
    map.initial = vec![
        InitialEntity { owner: 0, item: MCV, at: GridPos { x: 1, y: 1 } },
        InitialEntity { owner: 0, item: MCV, at: GridPos { x: 5, y: 5 } },
    ];
    let err = validate_map(&map, &r).expect_err("同席位第二个 MCV 必须拒绝");
    assert!(
        matches!(err, MapError::ExtraDeployableFactory { owner: 0 }),
        "应为 ExtraDeployableFactory，得到 {err:?}"
    );

    // 每席位各 1 个 → 合法。
    map.initial = vec![
        InitialEntity { owner: 0, item: MCV, at: GridPos { x: 1, y: 1 } },
        InitialEntity { owner: 1, item: MCV, at: GridPos { x: 5, y: 5 } },
    ];
    assert!(validate_map(&map, &r).is_ok(), "每席位 ≤ 1 个建造手段类初始实体必须合法");
}

/// 同席位 2 个 `Conyard`（建造厂本体）初始实体 → 同样拒绝：
/// 建造厂本体也是建造手段类，不得绕过「禁第二基地」闸。
#[test]
fn test_map_initial_two_conyards_rejected() {
    let r = rules();
    let mut map = blank_map(16, 16);
    map.initial = vec![
        InitialEntity { owner: 0, item: CONYARD, at: GridPos { x: 1, y: 1 } },
        InitialEntity { owner: 0, item: CONYARD, at: GridPos { x: 8, y: 8 } },
    ];
    let err = validate_map(&map, &r).expect_err("同席位第二个建造厂必须拒绝");
    assert!(
        matches!(err, MapError::ExtraDeployableFactory { owner: 0 }),
        "应为 ExtraDeployableFactory，得到 {err:?}"
    );
}

/// 同席位 1 建造厂 + 1 MCV（混合变体）→ 同样拒绝（按建造手段类计数，不是按变体）。
#[test]
fn test_map_initial_conyard_plus_mcv_rejected() {
    let r = rules();
    let mut map = blank_map(16, 16);
    map.initial = vec![
        InitialEntity { owner: 0, item: CONYARD, at: GridPos { x: 1, y: 1 } },
        InitialEntity { owner: 0, item: MCV, at: GridPos { x: 8, y: 8 } },
    ];
    let err = validate_map(&map, &r).expect_err("同席位建造厂 + MCV 必须拒绝");
    assert!(
        matches!(err, MapError::ExtraDeployableFactory { owner: 0 }),
        "应为 ExtraDeployableFactory，得到 {err:?}"
    );
}

/// 两席位各 1 个建造手段类、任一变体混合 → 合法。
#[test]
fn test_map_initial_one_per_seat_mixed_variants_ok() {
    let r = rules();
    let mut map = blank_map(16, 16);
    map.initial = vec![
        InitialEntity { owner: 0, item: CONYARD, at: GridPos { x: 1, y: 1 } },
        InitialEntity { owner: 1, item: MCV, at: GridPos { x: 8, y: 8 } },
    ];
    assert!(validate_map(&map, &r).is_ok(), "每席位各 1 个建造手段类（任一变体）必须合法");
}

// ===========================================================================
// ruleset_hash：数值换算常量必须计入（Task 6 移交点验）
// ===========================================================================

/// 改 scale 常量（`coord_scale`/`hp_scale`/`money_scale`/`tick_hz`）→ `ruleset_hash` 必变；
/// 同规则集必同哈希；条目数值变更也计入。
#[test]
fn test_ruleset_hash_includes_scale_constants() {
    let base = rules();
    let h0 = base.hash();
    assert_eq!(h0, base.hash(), "同规则集必须同哈希");

    let mut r = base.clone();
    r.coord_scale += 1;
    assert_ne!(r.hash(), h0, "coord_scale 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.hp_scale += 1;
    assert_ne!(r.hash(), h0, "hp_scale 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.money_scale += 1;
    assert_ne!(r.hash(), h0, "money_scale 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.tick_hz += 1;
    assert_ne!(r.hash(), h0, "tick_hz 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.items.get_mut(&MCV).expect("MCV 条目应存在").hp += 1;
    assert_ne!(r.hash(), h0, "条目数值必须计入 ruleset_hash");

    let mut r = base.clone();
    r.items.get_mut(&CONYARD).expect("建造厂条目应存在").build_time += 1;
    assert_ne!(r.hash(), h0, "build_time 必须计入 ruleset_hash");

    let mut r = base.clone();
    r.items.get_mut(&CONYARD).expect("建造厂条目应存在").speed += 1;
    assert_ne!(r.hash(), h0, "speed 必须计入 ruleset_hash");
}

/// 开局资金数据驱动 + 计入 `ruleset_hash`（影响胜负的数值，决议 5/设计
/// 「数据表规定的起始单位/资金」）：真表 10000、缺省同默认、负值拒载、扰动必变哈希。
#[test]
fn test_starting_funds_ruleset_data_and_hash() {
    let r = rules();
    assert_eq!(r.starting_funds, 10_000, "first.toml 开局资金钉死 10000");
    assert_eq!(
        r.starting_funds,
        engine::DEFAULT_STARTING_FUNDS,
        "数据表值与缺省口径一致"
    );

    // 缺省 = 默认；显式覆盖生效。
    let def = Ruleset::from_toml("").expect("空表应可加载");
    assert_eq!(def.starting_funds, engine::DEFAULT_STARTING_FUNDS, "缺键取默认开局资金");
    let custom = Ruleset::from_toml("starting_funds = 500\n").expect("覆盖值应可加载");
    assert_eq!(custom.starting_funds, 500, "数据表覆盖生效");

    // 负值拒载（起点倒欠 = 非法数据）。
    assert!(
        Ruleset::from_toml("starting_funds = -1\n").is_err(),
        "starting_funds 为负必须拒载"
    );

    // 扰动必变哈希（影响胜负的数值入 ruleset_hash）。
    let h0 = r.hash();
    let mut r2 = r.clone();
    r2.starting_funds += 1;
    assert_ne!(r2.hash(), h0, "starting_funds 必须计入 ruleset_hash");
}

/// **拒绝开局缝合线（裁定钉死）**：`Engine::new` / `Engine::new_with_world` 的
/// `validate_map` 失败必须返回 `InitError::Map(...)`（断言错误**变体**，非 `is_err`）
/// ——每席位 2 个建造手段类初始实体（Task 8 `ExtraDeployableFactory` 场景）拒绝；
/// 合法地图正常构造的对照断言（防「永远拒」假绿）。
#[test]
fn test_engine_construction_rejects_invalid_map() {
    let r = rules();
    // 非法地图：席位 0 两个 MCV（不重叠 → 各计 1 建造手段类 → 超限）。
    let bad = MapData {
        w: 8,
        h: 8,
        walk: vec![1; 64],
        build: vec![1; 64],
        ore: vec![0; 64],
        ore_regen_per_tick: 0,
        initial: vec![
            InitialEntity { owner: 0, item: MCV, at: GridPos { x: 1, y: 1 } },
            InitialEntity { owner: 0, item: MCV, at: GridPos { x: 4, y: 1 } },
        ],
    };
    // 先证伪「校验器本身」场景成立（Task 8 口径），再钉引擎构造层。
    assert_eq!(
        validate_map(&bad, &r),
        Err(MapError::ExtraDeployableFactory { owner: 0 }),
        "夹具必须是 ExtraDeployableFactory 场景"
    );

    // `Engine::new` 拒绝：断言错误变体（非 `is_err`；不用 `expect_err`——`Engine` 无 Debug）。
    let err = match Engine::new(EngineConfig::default(), 0xDEAD_BEEF, bad.clone(), r.clone()) {
        Err(e) => e,
        Ok(_) => panic!("非法地图必须拒绝开局（Engine::new）"),
    };
    assert!(
        matches!(&err, InitError::Map(MapError::ExtraDeployableFactory { owner }) if *owner == 0),
        "拒绝开局须返回 InitError::Map(ExtraDeployableFactory)：{err:?}"
    );

    // `new_with_world` 同一拒绝路径（预置世界构造同样把关）。
    let err =
        match Engine::new_with_world(EngineConfig::default(), world(vec![]), bad, r.clone()) {
            Err(e) => e,
            Ok(_) => panic!("非法地图必须拒绝开局（Engine::new_with_world）"),
        };
    assert!(
        matches!(&err, InitError::Map(MapError::ExtraDeployableFactory { owner }) if *owner == 0),
        "预置世界构造同样拒绝：{err:?}"
    );

    // 对照（防「永远拒」假绿）：合法地图正常构造，初始实体照常 materialize。
    let good = MapData {
        w: 8,
        h: 8,
        walk: vec![1; 64],
        build: vec![1; 64],
        ore: vec![0; 64],
        ore_regen_per_tick: 0,
        initial: vec![InitialEntity { owner: 0, item: MCV, at: GridPos { x: 1, y: 1 } }],
    };
    let e = Engine::new(EngineConfig::default(), 0xDEAD_BEEF, good, r)
        .expect("合法地图必须正常构造（拒绝路径不能变「永远拒」）");
    assert_eq!(e.world().entities.len(), 1, "合法地图初始实体照常入世界");
    assert_eq!(e.world().entities[&0].kind, MCV);
}

/// [`MapData::hash`] 覆盖全部静态定义：`w`/`h`/`walk`/`build`/`ore`/`initial`
/// 逐项扰动必变哈希、同地图必同哈希（日志头/握手 `map_hash` 真哈希口径）。
#[test]
fn test_map_hash_covers_all_static_data() {
    let map = MapData::from_toml(DUEL_64_TOML).expect("duel_64 应可加载");
    let h0 = map.hash();
    assert_eq!(h0, map.hash(), "同地图必须同哈希");

    let mut m = map.clone();
    m.w += 1;
    assert_ne!(m.hash(), h0, "w 必须入 map_hash");

    let mut m = map.clone();
    m.walk[100] ^= 1;
    assert_ne!(m.hash(), h0, "walk 层必须入 map_hash");

    let mut m = map.clone();
    m.build[100] ^= 1;
    assert_ne!(m.hash(), h0, "build 层必须入 map_hash");

    let mut m = map.clone();
    m.ore[100] += 1;
    assert_ne!(m.hash(), h0, "ore 层必须入 map_hash");

    // 预留字段也参与哈希（v1 默认 0、不实现再生；避免未来数据静默不进哈希）。
    let mut m = map.clone();
    m.ore_regen_per_tick = 1;
    assert_ne!(m.hash(), h0, "ore_regen_per_tick 预留字段必须入 map_hash");

    let mut m = map.clone();
    m.initial.push(InitialEntity {
        owner: 0,
        item: MCV,
        at: GridPos { x: 30, y: 30 },
    });
    assert_ne!(m.hash(), h0, "initial 必须入 map_hash");
}

/// 地图初始实体 materialize 一律走 `initial_deploy_state`/`initial_miner_state`
/// （必办项③红线的建立端）：`deploy: Some(_)` ⟺ 建造手段类、`miner: Some(_)` ⟺
/// `mine_ore` 能力——duel_64 两席位各 1 MCV：`McvMobile` + 无矿车态、满血、
/// id 按文件序 0..n。
#[test]
fn test_map_initial_entities_carry_capability_invariants() {
    let map = MapData::from_toml(DUEL_64_TOML).expect("duel_64 应可加载");
    let r = rules();
    let entities = map.initial_entities(&r);
    assert_eq!(entities.len(), 2, "两席位各 1 MCV");
    for (i, e) in entities.iter().enumerate() {
        let def = &r.items[&e.kind];
        assert_eq!(e.id, i as u64, "id 按 initial 文件内序分配");
        assert_eq!(e.kind, MCV);
        assert_eq!(e.hp, def.hp, "满血开局");
        assert_eq!(
            e.deploy.is_some(),
            def.build_method().is_some(),
            "deploy: Some ⟺ 建造手段类（initial_deploy_state 建立）"
        );
        assert_eq!(
            e.miner.is_some(),
            def.mine_ore.is_some(),
            "miner: Some ⟺ mine_ore 能力（initial_miner_state 建立）"
        );
    }
    assert_eq!(entities[0].deploy, Some(engine::DeployState::McvMobile), "MCV = 可机动");
    assert_eq!((entities[0].owner, entities[1].owner), (0, 1));
    assert_eq!(entities[0].pos_x, Fixed(12 * COORD_SCALE), "锚点 = 占地左上角格 × COORD_SCALE");
    assert_eq!(entities[0].pos_y, Fixed(29 * COORD_SCALE));
}

// ===========================================================================
// 数据表加载：data/factions/first.toml、data/maps/duel_64.toml
// ===========================================================================

/// 阵营表可加载：9 个条目齐全、建造手段锚点正确、换算常量取协议常量。
#[test]
fn test_ruleset_loads_first_faction_toml() {
    let r = rules();
    assert_eq!(r.items.len(), 9, "第一版条目 MCV/建造厂/电厂/精炼/矿车/兵营/车厂/步兵/载具");
    for id in 1..=9 {
        assert!(r.items.contains_key(&id), "缺条目 {id}");
    }
    // 换算常量口径 = 协议常量（ruleset_hash 计入它们）。
    assert_eq!(r.coord_scale, COORD_SCALE);
    assert_eq!(r.hp_scale, engine::HP_SCALE);
    assert_eq!(r.money_scale, engine::MONEY_SCALE);

    // 建造手段锚点：MCV = CanDeploy→建造厂 类；建造厂本体 = Conyard。
    let mcv = r.items.get(&MCV).expect("MCV 条目应存在");
    assert!(mcv.can_deploy && mcv.produces_conyard && !mcv.is_conyard);
    assert_eq!(mcv.build_method(), Some(BuildMethod::DeployableFactory));
    let cy = r.items.get(&CONYARD).expect("建造厂条目应存在");
    assert!(cy.is_conyard);
    assert_eq!(cy.build_method(), Some(BuildMethod::Conyard));
    assert_eq!(cy.build_time, 100, "建造厂施工时长钉死 100 tick（部署链消费）");
    assert_eq!(mcv.build_time, 1, "非部署链条目 build_time 不消费（数据占位 1）");
    // 移动速度（Task 14，Q10 定点格/tick）：建筑 0、单位非零，计入 ruleset_hash。
    assert_eq!(cy.speed, 0, "建筑速度 = 0（不可动）");
    assert_eq!(mcv.speed, 128, "MCV 速度钉死 0.125 格/tick");
    assert_eq!(r.items.get(&INFANTRY).unwrap().speed, 102, "步兵速度钉死 0.1 格/tick");
    // build_time 取值契约（必填、≥ 1）：缺字段/违例值一律拒载。
    assert!(
        Ruleset::from_toml(
            "[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nspeed = 1\n"
        )
        .is_err(),
        "build_time 缺字段必须拒载"
    );
    assert!(
        Ruleset::from_toml(
            "[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nbuild_time = 0\nspeed = 1\n"
        )
        .is_err(),
        "build_time = 0 必须拒载（施工时长 ≥ 1）"
    );
    // speed 取值契约（必填、0..=1048576）：缺字段/负值/越上限一律拒载。
    assert!(
        Ruleset::from_toml(
            "[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nbuild_time = 1\n"
        )
        .is_err(),
        "speed 缺字段必须拒载"
    );
    assert!(
        Ruleset::from_toml(
            "[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nbuild_time = 1\nspeed = -1\n"
        )
        .is_err(),
        "speed 负值必须拒载"
    );
    assert!(
        Ruleset::from_toml(
            "[[items]]\nid = 1\nname = \"x\"\nfootprint = [1, 1]\nhp = 1\ncost = 0\npower = 0\ncategory = \"vehicle\"\nbuild_time = 1\nspeed = 1048577\n"
        )
        .is_err(),
        "speed 越上限必须拒载（≤ 1048576）"
    );
    // 非建造手段条目无类别（兵营/车厂类）。
    let infantry = r.items.get(&INFANTRY).expect("步兵条目应存在");
    assert_eq!(infantry.build_method(), None);
    assert!(infantry.weapon.is_some(), "基础步兵应带武器条目");
}

/// duel_64 地图可加载且过校验：64×64 三层齐全、两席位各 1 个 MCV、有矿脉。
#[test]
fn test_map_loads_duel_64_toml() {
    let r = rules();
    let map = MapData::from_toml(DUEL_64_TOML).expect("data/maps/duel_64.toml 应可加载");
    assert_eq!((map.w, map.h), (64, 64));
    let n = (64 * 64) as usize;
    assert_eq!(map.walk.len(), n);
    assert_eq!(map.build.len(), n);
    assert_eq!(map.ore.len(), n);
    assert!(map.ore.iter().filter(|&&v| v > 0).count() > 0, "地图应有矿脉");

    assert_eq!(map.initial.len(), 2, "两席位各 1 个初始实体");
    let mut owners: Vec<PlayerId> = map.initial.iter().map(|e| e.owner).collect();
    owners.sort_unstable();
    assert_eq!(owners, vec![0, 1]);
    for e in &map.initial {
        let def = r.items.get(&e.item).expect("初始实体条目应存在");
        assert_eq!(def.build_method(), Some(BuildMethod::DeployableFactory), "初始实体应为 MCV 类");
    }

    validate_map(&map, &r).expect("duel_64 必须通过地图加载校验");
}

// ===========================================================================
// validate_map：几何/引用/重叠校验（失败必须拒绝开局）
// ===========================================================================

#[test]
fn test_validate_map_rejects_layer_size_mismatch() {
    let r = rules();
    let mut map = blank_map(8, 8);
    map.ore.pop();
    let err = validate_map(&map, &r).expect_err("层尺寸不符必须拒绝");
    assert!(matches!(err, MapError::LayerSizeMismatch { .. }), "应为 LayerSizeMismatch，得到 {err:?}");
}

#[test]
fn test_validate_map_rejects_unknown_item_and_out_of_bounds() {
    let r = rules();
    let mut map = blank_map(16, 16);
    map.initial = vec![InitialEntity { owner: 0, item: 999, at: GridPos { x: 1, y: 1 } }];
    let err = validate_map(&map, &r).expect_err("未知条目必须拒绝");
    assert!(matches!(err, MapError::UnknownItem { .. }), "应为 UnknownItem，得到 {err:?}");

    // MCV 2×2 在 (15,15) 越界。
    map.initial = vec![InitialEntity { owner: 0, item: MCV, at: GridPos { x: 15, y: 15 } }];
    let err = validate_map(&map, &r).expect_err("初始实体越界必须拒绝");
    assert!(matches!(err, MapError::OutOfBounds { .. }), "应为 OutOfBounds，得到 {err:?}");
}

#[test]
fn test_validate_map_rejects_blocked_cell_and_overlap() {
    let r = rules();
    // 初始实体压到不可建格。
    let mut map = blank_map(16, 16);
    map.build[(5 * 16 + 5) as usize] = 0;
    map.initial = vec![InitialEntity { owner: 0, item: MCV, at: GridPos { x: 5, y: 5 } }];
    let err = validate_map(&map, &r).expect_err("初始实体压不可建格必须拒绝");
    assert!(matches!(err, MapError::BlockedCell { .. }), "应为 BlockedCell，得到 {err:?}");

    // 初始实体互相重叠（非建造手段类，排除 ExtraDeployableFactory 干扰）。
    let mut map = blank_map(16, 16);
    map.initial = vec![
        InitialEntity { owner: 0, item: INFANTRY, at: GridPos { x: 2, y: 2 } },
        InitialEntity { owner: 1, item: INFANTRY, at: GridPos { x: 2, y: 2 } },
    ];
    let err = validate_map(&map, &r).expect_err("初始实体重叠必须拒绝");
    assert!(matches!(err, MapError::Occupied { .. }), "应为 Occupied，得到 {err:?}");
}

// ===========================================================================
// 开局配置：席位数 / 时基单真源
// ===========================================================================

/// 多席位上限 5：6 席必须明确拒绝开局。
#[test]
fn test_validate_map_rejects_more_than_five_players() {
    let r = rules();
    let mut map = blank_map(24, 24);
    map.initial = (0..6)
        .map(|i| InitialEntity {
            owner: i,
            item: MCV,
            at: GridPos { x: 1 + i32::from(i) * 3, y: 1 },
        })
        .collect();
    assert_eq!(
        validate_map(&map, &r),
        Err(MapError::TooManyPlayers { got: 6 }),
        "6 席位必须明确拒绝"
    );
    let err = match Engine::new(EngineConfig::default(), 7, map, r.clone()) {
        Err(e) => e,
        Ok(_) => panic!("6 席位必须拒绝开局（Engine::new）"),
    };
    assert!(
        matches!(err, InitError::Map(MapError::TooManyPlayers { got: 6 })),
        "Engine::new 须返回 InitError::Map(TooManyPlayers)：{err:?}"
    );
}

/// 5 席合法（每席 1 台 MCV）。
#[test]
fn test_validate_map_accepts_five_seats() {
    let r = rules();
    let mut map = blank_map(24, 24);
    map.initial = (0..5)
        .map(|i| InitialEntity {
            owner: i,
            item: MCV,
            at: GridPos { x: 1 + i32::from(i) * 4, y: 1 },
        })
        .collect();
    assert_eq!(validate_map(&map, &r), Ok(()));
}

/// 席位号必须连续：{0,2} 缺 1 → SeatGap。
#[test]
fn test_validate_map_rejects_seat_gap() {
    let r = rules();
    let mut map = blank_map(16, 16);
    map.initial = vec![
        InitialEntity { owner: 0, item: MCV, at: GridPos { x: 1, y: 1 } },
        InitialEntity { owner: 2, item: MCV, at: GridPos { x: 8, y: 8 } },
    ];
    assert_eq!(
        validate_map(&map, &r),
        Err(MapError::SeatGap { expected: 1, got: 2 }),
        "席位不连续必须拒绝"
    );
}

/// `EngineConfig::tick_hz` 必须等于 `Ruleset::tick_hz`（时基单真源；不一致拒绝开局，
/// 不靠 debug_assert 静默漂移）。
#[test]
fn test_engine_rejects_tick_hz_mismatch() {
    let cfg = EngineConfig { tick_hz: 30, ..EngineConfig::default() };
    let err = match Engine::new(cfg, 7, blank_map(8, 8), rules()) {
        Err(e) => e,
        Ok(_) => panic!("cfg.tick_hz 与 rules.tick_hz 不一致必须拒绝开局"),
    };
    assert!(
        matches!(&err, InitError::InvalidConfig(msg) if msg.contains("tick_hz")),
        "须报 InvalidConfig(tick_hz)：{err:?}"
    );
}

// ===========================================================================
// can_place：越界与未知条目
// ===========================================================================

#[test]
fn test_can_place_out_of_bounds_and_unknown_item() {
    let r = rules();
    let map = blank_map(16, 16);
    let w = world(Vec::new());

    // 建造厂 3×2 在 (15,15) 越界。
    let err = can_place(&map, &w, &r, CONYARD, GridPos { x: 15, y: 15 })
        .expect_err("越界放置必须拒绝");
    assert!(matches!(err, PlaceError::OutOfBounds { .. }), "应为 OutOfBounds，得到 {err:?}");

    let err = can_place(&map, &w, &r, 999, GridPos { x: 1, y: 1 })
        .expect_err("未知条目必须拒绝");
    assert!(matches!(err, PlaceError::UnknownItem { .. }), "应为 UnknownItem，得到 {err:?}");
}

// ===========================================================================
// to_toml：导出后回读必须与原图等价
// ===========================================================================

#[test]
fn to_toml_round_trip_preserves_map_hash() {
    for text in [DUEL_64_TOML, FIELD_96_TOML] {
        let m = MapData::from_toml(text).expect("内置图可加载");
        let again = MapData::from_toml(&m.to_toml("roundtrip"))
            .expect("to_toml 输出必须能被 from_toml 读回");
        assert_eq!(again, m);
        assert_eq!(again.hash(), m.hash());
    }
}

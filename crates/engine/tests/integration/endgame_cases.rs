//! 集成用例库（按主题分模块；本文件先建 `observe` 模块，Task 18）。
//!
//! # `observe` —— 观察过滤与经济摘要（Task 18，公平性关键）
//!
//! 按 slot 过滤的观察管线：**官方 Bot 与第三方 Bot 走同一过滤 API**
//! （[`engine::visible`] 单一入口，设计反目标「禁止仅官方全图」的落地）。
//! 参赛席位观察只含**可见实体** + **己方**经济摘要（**永不**含敌方资金/电力/
//! 产量）；Spectator 为**角色权限**的上帝全图 + 全部经济（与参赛观察分离，
//! 不是过滤开关的副作用）；协议**绝不输出小地图/空间聚合数据**。
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTree*`，时间只用逻辑 tick。

mod observe {
    use std::collections::{BTreeMap, BTreeSet};

    use engine::{
        build_observation, m0_map, visible, EconomySummary, Engine, EngineConfig, Entity,
        EntityId, Fixed, ItemId, MapState, MoveIntegrator, Observation, PlayerId, PlayerState,
        Role, RngState, Ruleset, VisionState, WorldState, COORD_SCALE,
    };
    use serde_json::Value;

    /// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
    const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

    /// 条目 ID 口径（与 `data/factions/first.toml` 一致）。
    const CONYARD: ItemId = 2;
    const POWER_PLANT: ItemId = 3;
    const REFINERY: ItemId = 4;

    // ---- 经济哨兵值（JSON 标量缺失断言用）----
    // 刻意与实体字段无碰撞：实体 id ≤ 3、kind 2..=4、hp 600、坐标 1024 的小倍数。
    /// 席位 0 资金。
    const P0_FUNDS: i64 = 1_111;
    /// 席位 1（敌方）资金。
    const P1_FUNDS: i64 = 424_242;
    /// 敌方电厂供电（测试本地规则表给的哨兵值）。
    const PLANT_SUPPLY: i64 = 777;
    /// 席位 0 精炼耗电（测试本地规则表给的哨兵值；条目 power = -555）。
    const REFINERY_DEMAND: i64 = 555;

    /// 测试本地规则表：电力值改哨兵值，让「敌方电力」在 JSON 里可唯一识别
    /// （真实表 power = 100/-50，与坐标等标量易碰撞）。
    fn rules() -> Ruleset {
        let mut r = Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应加载");
        r.items.get_mut(&POWER_PLANT).expect("电厂条目应存在").power = PLANT_SUPPLY;
        r.items.get_mut(&REFINERY).expect("精炼条目应存在").power = -REFINERY_DEMAND;
        r
    }

    /// 实体构造（`pos` = 占地矩形左上角格；非部署链、无矿车）。
    fn ent(id: EntityId, owner: PlayerId, kind: ItemId, gx: i64, gy: i64) -> Entity {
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
            deploy: None,
            miner: None,
        }
    }

    /// 两席位夹具：
    /// - 席位 0：建造厂（power 0）+ 精炼（power −555）→ 供给 0 / 需求 555；
    /// - 席位 1（敌方）：建造厂 + 电厂（power 777）→ 供给 777 / 需求 0。
    fn world() -> WorldState {
        let mut entities = BTreeMap::new();
        for e in [
            ent(0, 0, CONYARD, 0, 0),
            ent(1, 0, REFINERY, 1, 0),
            ent(2, 1, CONYARD, 5, 0),
            ent(3, 1, POWER_PLANT, 6, 0),
        ] {
            entities.insert(e.id, e);
        }
        let mut players = BTreeMap::new();
        players.insert(0, PlayerState { funds: P0_FUNDS });
        players.insert(1, PlayerState { funds: P1_FUNDS });
        WorldState {
            tick: 0,
            rng: RngState(0),
            players,
            entities,
            queues: BTreeMap::new(),
            map: MapState { w: 0, h: 0, cells: Vec::new(), ore_amounts: BTreeMap::new() },
            pending_placement: Vec::new(),
            next_entity_id: 4,
        }
    }

    /// 递归收集 JSON 对象键（键集断言用）。
    fn keys_of(v: &Value, out: &mut BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                for (k, sub) in m {
                    out.insert(k.clone());
                    keys_of(sub, out);
                }
            }
            Value::Array(items) => {
                for sub in items {
                    keys_of(sub, out);
                }
            }
            _ => {}
        }
    }

    fn key_set(v: &Value) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        keys_of(v, &mut out);
        out
    }

    fn keys<const N: usize>(names: [&str; N]) -> BTreeSet<String> {
        names.map(String::from).into_iter().collect()
    }

    // =======================================================================
    // brief Step 1 用例 1：敌方经济不可见（参赛），上帝旁观可见
    // =======================================================================

    /// `test_observation_filter_enemy_economic_hidden`：参赛观察**永远**看不到
    /// 敌方资金/电力/产量——构造敌方有钱（424242）有电（777）断言缺失；上帝
    /// 旁观（角色权限）可以看到全场经济。
    #[test]
    fn test_observation_filter_enemy_economic_hidden() {
        let world = world();
        let rules = rules();
        let vision = VisionState::all_visible();

        // 参赛席位 0：经济摘要 = 己方；敌方资金/电力在 JSON 里缺失。
        let obs = build_observation(&world, &rules, 0, Role::Player, &vision);
        assert_eq!(
            obs.economy,
            EconomySummary {
                funds: P0_FUNDS,
                power_supply: 0,
                power_demand: REFINERY_DEMAND,
            },
            "参赛经济摘要只填己方"
        );
        assert!(obs.spectator_economy.is_none(), "参赛观察不得挂全场经济");
        let json = serde_json::to_string(&obs).expect("序列化不应失败");
        assert!(!json.contains("424242"), "敌方资金绝不出现在参赛观察 JSON: {json}");
        assert!(!json.contains("777"), "敌方供电绝不出现在参赛观察 JSON: {json}");

        // 上帝旁观：全场经济可见（每席位一份、PlayerId 升序）。
        let god = build_observation(&world, &rules, 0, Role::Spectator, &vision);
        let all = god.spectator_economy.as_ref().expect("旁观必须带全场经济");
        assert_eq!(
            all,
            &vec![
                (
                    0,
                    EconomySummary {
                        funds: P0_FUNDS,
                        power_supply: 0,
                        power_demand: REFINERY_DEMAND,
                    }
                ),
                (
                    1,
                    EconomySummary {
                        funds: P1_FUNDS,
                        power_supply: PLANT_SUPPLY,
                        power_demand: 0,
                    }
                ),
            ],
            "旁观经济 = 每席位一份、PlayerId 升序"
        );
        let gjson = serde_json::to_string(&god).expect("序列化不应失败");
        assert!(gjson.contains("424242"), "上帝旁观可以看到敌方资金: {gjson}");
        assert!(gjson.contains("777"), "上帝旁观可以看到敌方供电: {gjson}");
    }

    // =======================================================================
    // brief Step 1 用例 2：协议绝不输出小地图/空间聚合数据
    // =======================================================================

    /// `test_observation_contains_no_spatial_aggregation`：`Observation` 序列化
    /// JSON 键集恰为「实体列表 + 经济摘要」（旁观另加 `spectator_economy`），
    /// **无** occupancy/minimap/grid 之类聚合面字段（设计明文：Bot 想聚合只能
    /// 自己算）。
    #[test]
    fn test_observation_contains_no_spatial_aggregation() {
        let world = world();
        let rules = rules();
        let vision = VisionState::all_visible();
        let player = build_observation(&world, &rules, 0, Role::Player, &vision);
        let god = build_observation(&world, &rules, 0, Role::Spectator, &vision);

        // 参赛观察键集 = tick/you + 实体字段 + 经济字段，恰如此多（多一键即失败）。
        assert_eq!(
            key_set(&serde_json::to_value(&player).expect("序列化不应失败")),
            keys([
                "tick", "you", "entities", "economy", "id", "owner", "kind", "pos_x", "pos_y",
                "hp", "funds", "power_supply", "power_demand",
            ]),
            "参赛观察只含实体列表 + 经济摘要"
        );
        // 旁观观察键集 = 上者 + spectator_economy（每席位一份，无新字段面）。
        assert_eq!(
            key_set(&serde_json::to_value(&god).expect("序列化不应失败")),
            keys([
                "tick", "you", "entities", "economy", "spectator_economy", "id", "owner",
                "kind", "pos_x", "pos_y", "hp", "funds", "power_supply", "power_demand",
            ]),
            "旁观观察只多一个全场经济，无任何聚合面"
        );

        // 禁词兜底（小地图/空间聚合语义一律不得出现在协议输出）。
        for name in
            ["minimap", "occupancy", "grid", "heatmap", "region", "chunk", "sector", "spatial"]
        {
            assert!(!player_json(&player).contains(name), "参赛观察含禁词 {name}");
            assert!(!player_json(&god).contains(name), "旁观观察含禁词 {name}");
        }
    }

    fn player_json(obs: &Observation) -> String {
        serde_json::to_string(obs).expect("序列化不应失败").to_lowercase()
    }

    // =======================================================================
    // 补用例：两参赛席位观察互不含对方经济
    // =======================================================================

    /// 两参赛席位（席位 0 / 席位 1）观察互不含对方经济：各填己方、各缺对方
    /// 的资金/电力哨兵值，且都不挂 `spectator_economy`。
    #[test]
    fn test_player_slot_observations_exclude_peer_economy() {
        let world = world();
        let rules = rules();
        let vision = VisionState::all_visible();

        let obs0 = build_observation(&world, &rules, 0, Role::Player, &vision);
        let obs1 = build_observation(&world, &rules, 1, Role::Player, &vision);
        assert_eq!(
            obs0.economy,
            EconomySummary { funds: P0_FUNDS, power_supply: 0, power_demand: REFINERY_DEMAND }
        );
        assert_eq!(
            obs1.economy,
            EconomySummary {
                funds: P1_FUNDS,
                power_supply: PLANT_SUPPLY,
                power_demand: 0,
            }
        );
        assert!(
            obs0.spectator_economy.is_none() && obs1.spectator_economy.is_none(),
            "参赛观察一律不挂全场经济"
        );

        let j0 = player_json(&obs0);
        let j1 = player_json(&obs1);
        assert!(!j0.contains("424242") && !j0.contains("777"), "席位 0 观察含席位 1 经济: {j0}");
        assert!(!j1.contains("1111") && !j1.contains("555"), "席位 1 观察含席位 0 经济: {j1}");
    }

    // =======================================================================
    // 补用例：过滤 API 单一入口（全图实现是 vision 实现的一种）
    // =======================================================================

    /// 过滤 API 单一入口：参赛观察实体集**恰好**是 [`visible`] 输出（官方/第三方
    /// Bot 一律同函数）；第一版 [`VisionState::all_visible`] = 全图可见，是该
    /// 入口的一种实现（加真雾战只换实现、Bot 不重写）。
    #[test]
    fn test_vision_filter_single_entry() {
        let world = world();
        let rules = rules();
        let vision = VisionState::all_visible();

        // 全图实现 = vision 的一种实现：all_visible 下可见集 = 全实体表。
        let all_ids: Vec<EntityId> = world.entities.keys().copied().collect();
        let seen_ids: Vec<EntityId> = visible(&world, 0, &vision).iter().map(|e| e.id).collect();
        assert_eq!(seen_ids, all_ids, "第一版全图可见");

        // 参赛观察实体集 = 过滤入口输出（单一入口）。
        for viewer in [0, 1] {
            let obs = build_observation(&world, &rules, viewer, Role::Player, &vision);
            let obs_ids: Vec<EntityId> = obs.entities.iter().map(|v| v.id).collect();
            let vis_ids: Vec<EntityId> =
                visible(&world, viewer, &vision).iter().map(|e| e.id).collect();
            assert_eq!(obs_ids, vis_ids, "席位 {viewer} 观察必须恰好是 visible() 输出");
        }
    }

    // =======================================================================
    // 补用例：Spectator = 角色权限（上帝全图 + 全部经济）
    // =======================================================================

    /// Spectator 上帝全图 + 全部经济（角色权限，与参赛观察分离）：实体不过滤
    /// 全量可见；`economy` 无己方概念（填零，全场经济在 `spectator_economy`）。
    #[test]
    fn test_spectator_god_view_full_map_and_all_economy() {
        let world = world();
        let rules = rules();
        let vision = VisionState::all_visible();
        let god = build_observation(&world, &rules, 2, Role::Spectator, &vision);

        let ids: Vec<EntityId> = god.entities.iter().map(|v| v.id).collect();
        assert_eq!(ids, vec![0, 1, 2, 3], "旁观全图：全部实体可见（含敌方）");
        assert_eq!(
            god.economy,
            EconomySummary { funds: 0, power_supply: 0, power_demand: 0 },
            "旁观无己方经济（全场经济在 spectator_economy）"
        );
        assert_eq!(
            god.spectator_economy.as_ref().expect("旁观必须带全场经济").len(),
            2,
            "全场经济每席位一份"
        );
    }

    // =======================================================================
    // 补用例：Engine::observation 按 tick 产出真观察帧（替换占位帧）
    // =======================================================================

    /// [`Engine::observation`] 按 tick 调用即得该席位的过滤后观察帧（tick = 世界
    /// tick、`you` = 席位），参赛/旁观分级同 [`build_observation`]。
    #[test]
    fn test_engine_observation_per_tick() {
        let engine = Engine::new_with_world(
            EngineConfig::default(),
            world(),
            m0_map(),
            rules(),
        )
        .expect("构造引擎不应失败");

        let obs = engine.observation(0, Role::Player);
        assert_eq!(obs.tick, engine.world().tick, "观察 tick = 世界 tick");
        assert_eq!(obs.you, 0, "you = 观察席位");
        assert_eq!(obs.economy.funds, P0_FUNDS, "经济摘要 = 己方");
        assert_eq!(obs.entities.len(), 4, "第一版全图可见");

        let god = engine.observation(2, Role::Spectator);
        assert!(god.spectator_economy.is_some(), "旁观带全场经济");

        let mut engine = engine;
        engine.step();
        let obs2 = engine.observation(0, Role::Player);
        assert_eq!(obs2.tick, 1, "世界推进一 tick，观察 tick 跟随");
    }
}

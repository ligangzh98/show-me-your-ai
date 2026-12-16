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
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    use engine::{
        build_observation, m0_map, visible, EconomySummary, Engine, EngineConfig, Entity,
        EntityId, Fixed, ItemCategory, ItemId, MapState, MoveIntegrator, Observation, PlayerId,
        PlayerState, ProductionCategory, QueueEntry, QueueItemView, Role, RngState, Ruleset,
        VisionState, WorldState, COORD_SCALE,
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
            auto_attack: false,
            repairing: false,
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
            map: MapState::new(0, 0, Vec::new(), BTreeMap::new()),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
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
    /// JSON 键集恰为「实体列表 + 己方生产面 + 经济摘要 + **矿脉地形**」
    /// （旁观另加 `spectator_economy`），**无** occupancy/minimap/grid 之类
    /// 聚合面字段（设计明文：Bot 想聚合只能自己算）。
    ///
    /// 注意 `ore` 不是聚合面：矿脉是**地形**（双方都看得见、客户端本地也有初始图），
    /// 下发的是「剩余储量」稀疏列表——不含任何单位/占领/聚合格，缺了它客户端
    /// 就无法表现「采空」（本测试的禁词表仍把 minimap/occupancy 等列为红线）。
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
                "tick", "you", "entities", "economy", "production", "pending_placement", "ore",
                // PF5：新增 ore_tick（最近一次全量 ore 的 tick）。
                "ore_tick", "allies", "alive_players", "eliminated",
                "id", "owner", "kind", "pos_x", "pos_y", "hp", "repairing", "primary",
                "attack_cooldown", "funds", "power_supply", "power_demand",
            ]),
            "参赛观察只含实体列表 + 己方生产面 + 经济摘要"
        );
        // 旁观观察键集 = 上者 + spectator_economy（每席位一份，无新字段面）。
        assert_eq!(
            key_set(&serde_json::to_value(&god).expect("序列化不应失败")),
            keys([
                "tick", "you", "entities", "economy", "spectator_economy", "production",
                "pending_placement", "ore", "ore_tick", "allies", "alive_players", "eliminated",
                "id", "owner", "kind", "pos_x", "pos_y", "hp",
                "repairing", "primary", "attack_cooldown", "funds", "power_supply",
                "power_demand",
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

    // =======================================================================
    // Task 22 协议补全：己方生产队列 + 完成未放置（敌方永不外泄）
    // =======================================================================

    /// 参赛观察携带**己方**生产队列与完成未放置（按类别/FIFO/完成序），
    /// 敌方同名数据绝不出现；旁观无己方概念 → 两字段恒空。
    #[test]
    fn test_own_production_queue_and_pending_placement_only_for_owner() {
        let mut world = world();
        world.queues.insert(
            (0, ItemCategory::Building),
            VecDeque::from(vec![QueueEntry { item: 3, progress: 400_000, total: 600_000, paid: 0 }]),
        );
        world.queues.insert(
            (1, ItemCategory::Vehicle),
            VecDeque::from(vec![QueueEntry { item: 9, progress: 1_400_000, total: 1_400_000, paid: 0 }]),
        );
        world.pending_placement = vec![(0, 4), (1, 7), (0, 3)];

        let rules = rules();
        let vision = VisionState::all_visible();

        let o0 = build_observation(&world, &rules, 0, Role::Player, &vision);
        assert_eq!(
            o0.production,
            vec![QueueItemView {
                item: 3,
                category: ProductionCategory::Building,
                progress: 400_000,
                total: 600_000,
            }],
            "席位 0 只看到己方生产队列（含类别/进度/总量）"
        );
        assert_eq!(o0.pending_placement, vec![4, 3], "完成未放置 = 己方、完成序");

        let o1 = build_observation(&world, &rules, 1, Role::Player, &vision);
        assert_eq!(
            o1.production,
            vec![QueueItemView {
                item: 9,
                category: ProductionCategory::Vehicle,
                progress: 1_400_000,
                total: 1_400_000,
            }],
            "席位 1 只看到己方生产队列"
        );
        assert_eq!(o1.pending_placement, vec![7], "席位 1 只看到己方待放置");

        // 旁观 = 角色权限上帝全图，但**无己方概念**：生产面恒空（经济走
        // spectator_economy，生产队列不是全图信息）。
        let god = build_observation(&world, &rules, 8, Role::Spectator, &vision);
        assert!(god.production.is_empty(), "旁观观察无己方生产队列");
        assert!(god.pending_placement.is_empty(), "旁观观察无己方待放置");

        // 敌方生产面在己方 JSON 中不出现（条目 9/7 是敌方队列/待放置哨兵）。
        let j0 = player_json(&o0);
        assert!(!j0.contains("\"item\":9"), "席位 0 观察泄漏敌方队列条目: {j0}");
        assert!(!j0.contains("\"pending_placement\":[7]"), "席位 0 观察泄漏敌方待放置: {j0}");
    }
}

// ===========================================================================
// M3：无头双 Bot 对战与第一版验收（Task 22）
// ===========================================================================
//
// 规约 M3-TDD 1/3 点名叫法逐字保留：
// - `test_headless_bot_vs_official_bot_completes_with_valid_endstate`：
//   内存内接入官方 Bot（`official::OfficialBot`，与第三方同公开面）+ 本地模拟
//   第三方 Bot，无头跑完 → 终局 ∈ win/lose/draw、reason 合法、无死循环。
// - `test_bot_late_command_dropped_not_block_tick`：过期指令丢弃、tick 照常推进。
//
// 纪律：只用逻辑 tick（`inject_now`）、容器 `BTree*`、不读墙钟；不启动真实
// TCP（规约硬规则：真实进程互操作走 `scripts/run_bot_match.sh` 手动验收）。
mod m3_match {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use bot_sdk::{connect_memory, BotError};
    use engine::{
        initial_miner_state, load_data, m0_map, m0_rules, run_headless, CommandKind, DeployState,
        DropReason, Engine, EngineConfig, Entity, EntityId, EntityView, Fixed, GridPos,
        HeadlessBot, ItemId, MapData, MapState, MoveIntegrator, NoOpRecord, Observation, Outcome,
        OutcomeView, PlayerCommand, PlayerId, PlayerState, Role, Ruleset, RngState, Session,
        SubmitError, Verdict, WorldState, COORD_SCALE,
    };
    use official::OfficialBot;

    /// 与真实 e2e 同 seed（`scripts/run_bot_match.sh` 缺省 7），便于日志对照。
    const SEED: u64 = 7;
    /// 对局预算（软超时 24000 tick；预算只防死循环）。
    const BUDGET: u64 = 30_000;

    /// 条目 id（`data/factions/first.toml`）。
    const MCV: ItemId = 1;
    const CONYARD: ItemId = 2;
    const POWER_PLANT: ItemId = 3;
    const REFINERY: ItemId = 4;
    const MINER: ItemId = 5;
    const WAR_FACTORY: ItemId = 7;

    /// 模拟第三方 Bot 的建造链（与 `bots/examples/python_miner` 同口径的弱 AI）。
    const BUILD_ORDER: [(ItemId, i64); 3] =
        [(POWER_PLANT, 600), (REFINERY, 2000), (WAR_FACTORY, 2000)];
    const MINER_COST: i64 = 1400;
    const DEPLOY_RETRY: u64 = 40;
    const PROBE_EVERY: u64 = 20;
    const PLACE_EVERY: u64 = 10;
    const PLACE_MAX: u32 = 40;
    const EST_MARGIN: u64 = 5;
    const TRAIN_EVERY: u64 = 40;
    const MINE_EVERY: u64 = 20;

    fn duel_data() -> (MapData, Ruleset) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/maps/duel_64.toml");
        load_data(&path).expect("装载 duel_64 不应失败")
    }

    fn log_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("engine_m3_{name}_{}.jsonl", std::process::id()))
    }

    /// 宿主生产者口径（`run_headless` 同源）：过滤管线 → 席位 ObsQueue。
    fn push(engine: &Engine, s: &Session) {
        let obs = engine.observation(s.slot, s.role.clone());
        engine.push_observation(&s.obs_queue, obs);
    }

    fn grid_of(e: &EntityView) -> (i32, i32) {
        (
            e.pos_x.div_euclid(engine::COORD_SCALE) as i32,
            e.pos_y.div_euclid(engine::COORD_SCALE) as i32,
        )
    }

    /// 模拟第三方 Bot（**只用公开观察面**：`&Observation` → `PlayerCommand`）：
    /// 部署 → 电厂 → 精炼 → 车厂 → 2 矿车 → 自动采矿；不主动出击（由官方 Bot
    /// 推平，验证完整对局能收敛到合法终局）。行为与 Python 示例同构。
    struct ThirdPartyMiner {
        player: PlayerId,
        seq: u64,
        stage: usize,
        sent_at: Option<u64>,
        funds_then: i64,
        confirmed: bool,
        ready_est: u64,
        place_attempts: u32,
        next_action: u64,
        next_deploy: u64,
        next_train: u64,
        next_mine: u64,
        cell_cursor: usize,
    }

    impl ThirdPartyMiner {
        fn new(player: PlayerId) -> Self {
            ThirdPartyMiner {
                player,
                seq: 0,
                stage: 0,
                sent_at: None,
                funds_then: 0,
                confirmed: false,
                ready_est: 0,
                place_attempts: 0,
                next_action: 0,
                next_deploy: 0,
                next_train: 0,
                next_mine: 0,
                cell_cursor: 0,
            }
        }

        fn cmd(&mut self, tick: u64, kind: CommandKind) -> PlayerCommand {
            self.seq += 1;
            PlayerCommand { player: self.player, seq: self.seq, tick, kind }
        }

        fn own<'a>(&self, obs: &'a Observation, kind: ItemId) -> Vec<&'a EntityView> {
            obs.entities
                .iter()
                .filter(|e| e.owner == self.player && e.kind == kind)
                .collect()
        }

        fn count(&self, obs: &Observation, kind: ItemId) -> u64 {
            self.own(obs, kind).len() as u64
        }

        fn anchor(&self, obs: &Observation) -> (i32, i32) {
            self.own(obs, CONYARD)
                .first()
                .copied()
                .or_else(|| self.own(obs, MCV).first().copied())
                .map(grid_of)
                .unwrap_or((0, 0))
        }

        /// 锚点周围 [-6..=6] 步长 3 的 24 格确定性序列（间距 ≥ 最大 footprint）。
        fn next_cell(&mut self, (ax, ay): (i32, i32)) -> GridPos {
            let mut cells = Vec::with_capacity(24);
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    cells.push((ax + dx * 3, ay + dy * 3));
                }
            }
            cells.sort_by_key(|&(x, y)| ((x - ax).abs() + (y - ay).abs(), y, x));
            let (x, y) = cells[self.cell_cursor % cells.len()];
            self.cell_cursor += 1;
            GridPos { x, y }
        }

        fn on_observation(&mut self, obs: &Observation) -> Vec<PlayerCommand> {
            let mut out = Vec::new();
            let tick = obs.tick;
            let funds = obs.economy.funds;

            // ① 部署基地车。
            if self.count(obs, CONYARD) == 0 && tick >= self.next_deploy {
                if let Some(mcv) = self.own(obs, MCV).first() {
                    out.push(self.cmd(tick, CommandKind::Deploy { unit: mcv.id }));
                    self.next_deploy = tick + DEPLOY_RETRY;
                }
            }

            // ② 建造链：Build 扣款确认 → 到点试 Place（实体出现收敛）。
            if self.stage < BUILD_ORDER.len() {
                let (item, cost) = BUILD_ORDER[self.stage];
                if self.count(obs, item) > 0 {
                    self.stage += 1;
                    self.sent_at = None;
                    self.confirmed = false;
                    self.place_attempts = 0;
                    self.next_action = 0;
                } else if self.sent_at.is_none() {
                    if tick >= self.next_action
                        && self.count(obs, CONYARD) > 0
                        && funds >= cost
                    {
                        out.push(self.cmd(tick, CommandKind::Build { item }));
                        self.sent_at = Some(tick);
                        self.funds_then = funds;
                        self.next_action = tick + PROBE_EVERY;
                    }
                } else if !self.confirmed {
                    if funds <= self.funds_then - cost {
                        self.confirmed = true;
                        let powered =
                            obs.economy.power_supply >= obs.economy.power_demand;
                        let speed = if powered { cost } else { cost * 4 };
                        self.ready_est = self.sent_at.expect("已发 Build") as u64
                            + u64::try_from(speed).unwrap_or(0)
                            + EST_MARGIN;
                    } else if tick >= self.next_action {
                        self.sent_at = None;
                        self.next_action = tick + PROBE_EVERY;
                    }
                } else if self.place_attempts >= PLACE_MAX {
                    self.sent_at = None;
                    self.confirmed = false;
                    self.place_attempts = 0;
                    self.next_action = tick + PROBE_EVERY;
                } else if tick >= self.ready_est && tick >= self.next_action {
                    let at = self.next_cell(self.anchor(obs));
                    out.push(self.cmd(tick, CommandKind::Place { item, at }));
                    self.place_attempts += 1;
                    self.next_action = tick + PLACE_EVERY;
                }
            }

            // ③ 2 矿车（经济底线）。
            if tick >= self.next_train
                && self.count(obs, WAR_FACTORY) > 0
                && self.count(obs, MINER) < 2
                && funds >= MINER_COST + 200
            {
                out.push(self.cmd(tick, CommandKind::Train { item: MINER }));
                self.next_train = tick + TRAIN_EVERY;
            }

            // ④ 自动采矿（`target: None` = 恢复/继续自动寻矿）。
            let miners: Vec<u64> = self.own(obs, MINER).iter().map(|e| e.id).collect();
            if !miners.is_empty() && tick >= self.next_mine {
                out.push(self.cmd(tick, CommandKind::Mine { units: miners, target: None }));
                self.next_mine = tick + MINE_EVERY;
            }
            out
        }
    }

    /// M3-TDD 1：无头官方 Bot vs 模拟第三方 Bot 跑完并得出合法终局；无死循环。
    /// 顺带钉死：地图矿量支撑一局（有消耗但未采空）、双 Bot 局旁观上帝全图且
    /// 发指令被引擎 `WrongRole` 拒绝、终局帧携带 `EndState`。
    #[test]
    fn test_headless_bot_vs_official_bot_completes_with_valid_endstate() {
        let cfg = EngineConfig::default();
        let (map, rules) = duel_data();
        let initial_ore: u32 = map.ore.iter().copied().sum();
        assert!(initial_ore > 0, "duel_64 必须有矿");

        let mut engine = Engine::new(cfg, SEED, map, rules).expect("构造引擎不应失败");
        let s0 = Session::bot_player(0);
        let s1 = Session::bot_player(1);
        let mut conn0 = connect_memory(&mut engine, s0.clone()).expect("内存连接不应失败");
        let mut conn1 = connect_memory(&mut engine, s1.clone()).expect("内存连接不应失败");
        let mut official = OfficialBot::new(0);
        let mut third = ThirdPartyMiner::new(1);

        // 开局首帧（tick 0 状态；与 run_headless/tcp_host 同口径）。
        push(&engine, &s0);
        push(&engine, &s1);

        let tick_len = 1000 / u64::from(cfg.tick_hz);
        let mut t = 0u64;
        while engine.end_state().is_none() && t < BUDGET {
            engine.inject_now(t * tick_len);
            if let Some(obs) = conn0.recv_obs().expect("官方收帧不应失败") {
                for cmd in official.on_observation(&obs) {
                    conn0.send(cmd).expect("官方发指令不应失败");
                }
            }
            if let Some(obs) = conn1.recv_obs().expect("第三方收帧不应失败") {
                for cmd in third.on_observation(&obs) {
                    conn1.send(cmd).expect("第三方发指令不应失败");
                }
            }
            conn0.flush_to(&mut engine).expect("官方提交不应失败");
            conn1.flush_to(&mut engine).expect("第三方提交不应失败");
            engine.step();
            t += 1;
            push(&engine, &s0);
            push(&engine, &s1);
        }

        // 合法终局：win/lose/draw 二席位齐套、reason 枚举合法（类型保证）、
        // 无死循环（预算内终局）。
        let end = engine.end_state().cloned().expect("双 Bot 对局必须在预算内终局（无死循环）");
        assert!(t < BUDGET, "终局必须在预算内（实际 t = {t}）");
        let seats: Vec<PlayerId> = end.detail.keys().copied().collect();
        assert_eq!(seats, vec![0, 1], "终局必须覆盖两席位");
        match end.outcome {
            Outcome::Winner(w) => {
                assert_eq!(end.detail[&w].verdict, Verdict::Win, "胜方 result = Win");
                for (p, r) in &end.detail {
                    if *p != w {
                        assert_eq!(r.verdict, Verdict::Lose, "败方 result = Lose");
                    }
                }
            }
            Outcome::Draw => {
                for r in end.detail.values() {
                    assert_eq!(r.verdict, Verdict::Draw, "平局双方 result = Draw");
                }
            }
        }

        // 矿量支撑一局：终局时矿脉未采空（经济不断粮；真实采集/全程矿量
        // 压力见 `test_duel_map_ore_supports_full_soft_timeout`）。
        let remaining_ore: u32 = engine.world().map.ore_amounts.values().copied().sum();
        assert!(
            remaining_ore > 0,
            "地图矿量必须支撑一局（剩余 {remaining_ore} / 初始 {initial_ore}）"
        );
        for p in [0u8, 1] {
            assert!(engine.world().players[&p].funds >= 0, "席位 {p} 资金不得为负");
        }

        // 终局帧：`Engine::observation`（宿主推帧同源）在终局时携带 EndState，
        // 客户端不必只看到 CONNECTION CLOSED。
        let final_obs = engine.observation(0, Role::Player);
        let wire = final_obs.end_state.as_ref().expect("终局帧必须携带 EndState");
        assert_eq!(wire.detail.len(), 2, "终局帧每席位一份 result");
        match (&wire.outcome, end.outcome) {
            (OutcomeView::Winner(w), Outcome::Winner(e)) => assert_eq!(*w, e),
            (OutcomeView::Draw, Outcome::Draw) => {}
            other => panic!("终局帧 outcome 与引擎裁决不一致: {other:?}"),
        }

        // 双 Bot 局旁观：上帝全图 + 全场经济；旁观发指令 → WrongRole（引擎侧）。
        let sp = Session::spectator(8);
        let mut conn_sp = connect_memory(&mut engine, sp.clone()).expect("旁观内存连接不应失败");
        let god = engine.observation(8, Role::Spectator);
        assert_eq!(
            god.entities.len(),
            engine.world().entities.len(),
            "旁观上帝全图：全部实体可见"
        );
        assert!(god.spectator_economy.is_some(), "旁观带全场经济");
        assert!(god.production.is_empty(), "旁观无己方生产队列");
        conn_sp
            .send(PlayerCommand {
                player: 8,
                seq: 1,
                tick: engine.world().tick,
                kind: CommandKind::Stop { units: Vec::new() },
            })
            .expect("旁观发指令不应失败（内存通道）");
        let err = conn_sp.flush_to(&mut engine).expect_err("旁观发指令必须被引擎拒绝");
        assert!(
            matches!(err, BotError::Submit(SubmitError::WrongRole)),
            "旁观必须 WrongRole: {err:?}"
        );
    }

    /// M3-TDD 3：Bot 指令超过截止窗口 → 丢弃记空操作；tick 继续推进不阻塞。
    #[test]
    fn test_bot_late_command_dropped_not_block_tick() {
        let cfg = EngineConfig::default();
        let mut engine =
            Engine::new(cfg, 0x22, m0_map(), m0_rules()).expect("构造引擎不应失败");
        let session = Session::bot_player(0);
        engine.attach_session(session.clone());

        // tick 0 截止 = 50ms（20 Hz），Bot 宽限 0ms → 51ms 即迟到。
        engine.inject_now(0);
        let late = PlayerCommand {
            player: 0,
            seq: 1,
            tick: 0,
            kind: CommandKind::Stop { units: Vec::new() },
        };
        engine.inject_now(51);
        assert_eq!(engine.submit(&session, late.clone()), Err(SubmitError::TooLate));
        assert_eq!(engine.world().tick, 0, "丢弃不入世界");

        // 世界照常推进；迟到指令记空操作进权威账本（不顺延到下 tick）。
        engine.step();
        assert_eq!(engine.world().tick, 1, "迟到指令不得阻塞 tick");
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        assert!(rec.applied.is_empty(), "迟到指令不得生效");
        assert_eq!(
            rec.no_ops,
            vec![NoOpRecord { player: 0, seq: 1, reason: DropReason::TooLate }],
            "迟到指令记空操作（reason = TooLate）"
        );

        // 下一 tick 按时指令正常生效；再连跑多 tick 证明世界不被拖死。
        engine.inject_now(50); // tick 1 截止 = 100ms，50ms 在窗口内
        let on_time = PlayerCommand {
            player: 0,
            seq: 2,
            tick: 1,
            kind: CommandKind::Stop { units: Vec::new() },
        };
        engine.submit(&session, on_time).expect("按时指令应入队");
        engine.step();
        assert_eq!(engine.world().tick, 2);
        assert_eq!(
            engine.applied_log().last().expect("必归档").applied.len(),
            1,
            "按时指令正常生效"
        );
        for _ in 0..5 {
            engine.step();
        }
        assert_eq!(engine.world().tick, 7, "tick 持续向前推进（无死循环）");
    }

    /// 终局帧推送：`run_headless` 收尾时把带 `EndState` 的最终观察强制入队
    /// （终局帧不被背压丢帧吞掉）。
    #[test]
    fn test_headless_final_frame_carries_end_state() {
        struct Resigner {
            player: PlayerId,
            sent: bool,
        }
        impl HeadlessBot for Resigner {
            fn on_observation(&mut self, obs: &Observation) -> Option<PlayerCommand> {
                if self.sent {
                    return None;
                }
                self.sent = true;
                Some(PlayerCommand {
                    player: self.player,
                    seq: 1,
                    tick: obs.tick,
                    kind: CommandKind::Resign,
                })
            }
        }
        struct Idle;
        impl HeadlessBot for Idle {
            fn on_observation(&mut self, _: &Observation) -> Option<PlayerCommand> {
                None
            }
        }

        let cfg = EngineConfig::default();
        let (map, rules) = duel_data();
        let s0 = Session::bot_player(0);
        let s1 = Session::bot_player(1);
        let path = log_path("final_frame");
        let summary = run_headless(
            cfg,
            SEED,
            50,
            &path,
            vec![
                (s0.clone(), Box::new(Resigner { player: 0, sent: false })),
                (s1.clone(), Box::new(Idle)),
            ],
            map,
            rules,
            engine::TeamAssignment::ffa(2),
        )
        .expect("无头对局不应失败");
        assert!(summary.end_state.is_some(), "投降必须形成终局");

        // 席位队列最后一条帧 = 终局帧（含 EndState；旁观/客户端可显示）。
        let mut last = None;
        while let Some(obs) = s0.obs_queue.pop() {
            last = Some(obs);
        }
        let final_obs = last.expect("终局帧必须已入队");
        let wire = final_obs.end_state.expect("最后一条观察必须携带 EndState");
        assert_eq!(wire.detail.len(), 2);
        assert!(
            matches!(wire.outcome, OutcomeView::Winner(1)),
            "席位 0 投降 → 席位 1 胜: {:?}",
            wire.outcome
        );

        let _ = std::fs::remove_file(&path);
    }

    fn mk_entity(
        id: EntityId,
        owner: PlayerId,
        kind: ItemId,
        gx: i32,
        gy: i32,
        conyard: bool,
        rules: &Ruleset,
    ) -> Entity {
        let def = rules.items.get(&kind).expect("条目应在数据表");
        Entity {
            id,
            owner,
            kind,
            pos_x: Fixed(i64::from(gx) * COORD_SCALE),
            pos_y: Fixed(i64::from(gy) * COORD_SCALE),
            hp: def.hp,
            move_int: MoveIntegrator { path_param: 0, remainder: Fixed(0) },
            order: None,
            move_target: None,
            attack_target: None,
            attack_cooldown: 0,
            auto_attack: false,
            repairing: false,
            deploy: if conyard {
                Some(DeployState::BuildingComplete { from_item: CONYARD })
            } else {
                None
            },
            miner: initial_miner_state(def),
        }
    }

    /// 成功标准 7（实跑验证，终审第二波改写）：默认不再生地图在 **24000 tick 软超时
    /// 上限**内不被采空。夹具给双方各 1 建造厂 + 1 精炼厂 + **2 矿车**（规则上限
    /// 口径），矿车从基地自动寻矿/真实行程/卸货连跑 24000 tick；剩余矿量 > 0 即
    /// 经济不断粮。
    ///
    /// 地图矿量口径（终审第二波用户拍板）：144 矿格 × 4000 = 576,000。原
    /// 20000/格（2,880,000）远超实际对局消耗（对局多在数千 tick 终局）；4000/格
    /// 仍足够 4 矿车在真实行程（8 tick/格）下跑满软超时（本用例钉死），同时让
    /// 「采空」在长局中真实可达（`test_real_map_ore_can_be_mined_out` 缩小矿量
    /// 一次性验证 0 并停采）。
    #[test]
    fn test_duel_map_ore_supports_full_soft_timeout() {
        let cfg = EngineConfig::default();
        let (map, rules) = duel_data();
        let initial_ore: u32 = map.ore.iter().copied().sum();
        assert_eq!(initial_ore, 576_000, "duel_64 矿量口径（144 格 × 4000）");

        let mut entities = BTreeMap::new();
        let mut id: EntityId = 0;
        // 基地位置（duel_64 两 MCV 锚点）；精炼同基地，矿车从基地出发。
        for &(owner, gx, gy) in &[(0u8, 12i32, 29i32), (1u8, 50, 29)] {
            for &(kind, conyard) in &[(CONYARD, true), (REFINERY, false)] {
                entities.insert(id, mk_entity(id, owner, kind, gx, gy, conyard, &rules));
                id += 1;
            }
            for _ in 0..2 {
                entities.insert(id, mk_entity(id, owner, MINER, gx, gy, false, &rules));
                id += 1;
            }
        }
        let mut players = BTreeMap::new();
        players.insert(0u8, PlayerState { funds: 10_000 });
        players.insert(1u8, PlayerState { funds: 10_000 });
        let world = WorldState {
            tick: 0,
            rng: RngState(0),
            players,
            entities,
            queues: BTreeMap::new(),
            map: MapState::new(map.w, map.h, map.walk.clone(), map.initial_state().ore_amounts),
            pending_placement: Vec::new(),
            primary_producer: BTreeMap::new(),
            next_entity_id: id,
        };
        let mut engine =
            Engine::new_with_world(cfg, world, map, rules).expect("构造引擎不应失败");

        for _ in 0..cfg.soft_timeout_ticks {
            engine.step();
        }
        let remaining_ore: u32 = engine.world().map.ore_amounts.values().copied().sum();
        assert!(
            remaining_ore > 0,
            "24000 tick 全速采集后矿量必须仍有剩余（初始 {initial_ore}，剩余 {remaining_ore}）"
        );
        assert!(
            remaining_ore < initial_ore,
            "夹具必须真实采集（初始 {initial_ore}，剩余 {remaining_ore}）"
        );
    }
}

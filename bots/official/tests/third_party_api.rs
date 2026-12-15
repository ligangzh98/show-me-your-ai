//! Task 21 Step 1 —— `test_third_party_bot_follows_public_observation_api`：
//! 内存模拟第三方 Bot **只经 `bot_sdk` 公开面**（`connect_memory` / `recv_obs` /
//! `send` / `flush_to`）收发，验证：
//!
//! - (a) 只见过滤观察——参赛帧无 `spectator_economy`、`economy` 只含己方、
//!   无聚合面字段（小地图/空间聚合协议禁出）；
//! - (b) 行为走同一校验——越权/非法指令被拒或空转（归属过滤静默跳过 /
//!   `WrongRole` / `DuplicateSeq`），引擎不崩、tick 照常推进；
//! - (c) 与官方 Bot 同权限（同输入同响应面）——同一指令由官方席位与第三方
//!   席位发出，引擎处置（受理/空转/拒绝原因/世界效果）逐项对称。
//!
//! 另钉官方 AI 的指令纪律（`seq` 严格递增、选择集只放己方单位、线格式单行）
//! 与「能采能造能推」最小功能面（[`OfficialBot`] 大脑**零 `engine` 依赖**，
//! 只消费 [`Observation`]、只产出 [`PlayerCommand`]）。
//!
//! 不起真实 TCP（规约硬规则）：真实 Python 进程互操作走手动验收
//! （`bots/examples/python_miner/README.md` 连接步骤）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bot_sdk::{connect_memory, BotError, Connection};
use engine::{Engine, EngineConfig, OrderSummary, Session, SubmitError};
use protocol::{CommandKind, EntityId, GridPos, Observation, PlayerCommand, PlayerId, Role};

use official::{items, OfficialBot};

/// 装载 duel_64 真地图 + 阵营规则表，构造引擎（两席位各 1 MCV 开局、资金 10000）。
fn duel_engine() -> Engine {
    let map_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/maps/duel_64.toml");
    let (map, rules) = engine::load_data(&map_path).expect("装载 duel_64 不应失败");
    Engine::new(EngineConfig::default(), 7, map, rules).expect("构造引擎不应失败")
}

/// 宿主生产者口径（`run_headless` 同源）：`Engine::observation`（过滤管线）→
/// `Engine::push_observation`（席位 ObsQueue，满则丢新帧）。
fn push(engine: &Engine, s: &Session) {
    let obs = engine.observation(s.slot, s.role.clone());
    engine.push_observation(&s.obs_queue, obs);
}

/// 消费侧出队到最新（背压丢帧 = 只看最新；`None` = 暂无帧）。
fn drain_latest(conn: &mut Connection) -> Option<Observation> {
    let mut latest = None;
    while let Some(obs) = conn.recv_obs().expect("收帧不应失败") {
        latest = Some(obs);
    }
    latest
}

/// 内存模拟第三方 Bot（夹具）：**只用 `bot_sdk` 公开面**收发——
/// `seq` 从 1 起严格递增（指令纪律同官方），指令内容按用例构造。
struct ThirdPartyBot {
    player: PlayerId,
    seq: u64,
}

impl ThirdPartyBot {
    fn new(player: PlayerId) -> Self {
        ThirdPartyBot { player, seq: 0 }
    }

    fn cmd(&mut self, tick: u64, kind: CommandKind) -> PlayerCommand {
        self.seq += 1;
        PlayerCommand { player: self.player, seq: self.seq, tick, kind }
    }
}

// 规约 M3-TDD 2（Task 21 Step 1 点名）。
#[test]
fn test_third_party_bot_follows_public_observation_api() {
    let mut engine = duel_engine();
    let s0 = Session::bot_player(0);
    let s1 = Session::bot_player(1);
    let mut conn0 = connect_memory(&mut engine, s0.clone()).expect("内存连接不应失败");
    let mut conn1 = connect_memory(&mut engine, s1.clone()).expect("内存连接不应失败");
    let mut official = OfficialBot::new(0);

    // 开局首帧（宿主生产者口径：tick 0 状态）。
    push(&engine, &s0);
    push(&engine, &s1);

    // 驱动 200 tick：官方 AI 全程走公开面（recv_obs → 大脑 → send → flush_to），
    // 第三方席位本阶段只收帧（指令面在 (b)/(c) 各小节验证）。
    let mut official_cmds: Vec<PlayerCommand> = Vec::new();
    let mut latest1: Option<Observation> = None;
    for t in 0..200u64 {
        engine.inject_now(t * 50);
        if let Some(obs) = conn0.recv_obs().expect("收帧不应失败") {
            let cmds = official.on_observation(&obs);
            official_cmds.extend(cmds.iter().cloned());
            for cmd in cmds {
                conn0.send(cmd).expect("发指令不应失败");
            }
        }
        conn0.flush_to(&mut engine).expect("官方提交不应失败");
        if let Some(obs) = drain_latest(&mut conn1) {
            latest1 = Some(obs);
        }
        engine.step();
        push(&engine, &s0);
        push(&engine, &s1);
    }
    if let Some(obs) = drain_latest(&mut conn1) {
        latest1 = Some(obs);
    }

    // ================= (a) 只见过滤观察 =================
    let obs1 = latest1.expect("第三方席位必须收到观察帧");
    assert_eq!(obs1.you, 1, "you = 观察席位");
    assert!(obs1.spectator_economy.is_none(), "参赛帧不得挂 spectator_economy");
    assert_eq!(obs1.economy.funds, engine.world().players[&1].funds, "economy 只含己方经济");
    // 哨兵：前 200 tick 官方席位已消费（部署 → 建造电厂入队扣款）→ 双方资金必须
    // 不同；若过滤管线把敌方经济漏进 `economy`，此处必被抓住。
    let p0_funds = engine.world().players[&0].funds;
    assert_ne!(obs1.economy.funds, p0_funds, "哨兵：敌方经济与己方不同（泄漏即失败）");
    // 公开面交付的帧 = 过滤管线同一入口产物（官方/第三方同构，无私有全图 API）。
    assert_eq!(obs1, engine.observation(1, Role::Player), "公开面帧 = 过滤管线产物");
    // 聚合面禁出（小地图/空间聚合只能由 Bot 自己算）。
    let line = serde_json::to_string(&obs1).expect("序列化不应失败");
    for bad in ["minimap", "occupancy", "grid", "heatmap", "region", "chunk", "sector", "spatial"] {
        assert!(!line.contains(bad), "观察 JSON 不得含聚合面字段（{bad}）");
    }
    let obj = serde_json::to_value(&obs1).expect("序列化不应失败");
    let mut keys: Vec<&str> = obj.as_object().expect("观察必须是对象").keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            // PF5：新增 ore_tick（最近一次全量 ore 的 tick）。
            "alive_players", "allies", "economy", "eliminated", "entities", "ore",
            "ore_tick", "pending_placement", "production", "tick", "you",
        ],
        "参赛帧键集恰为过滤面（实体 + 己方经济 + 己方生产面 + 矿脉地形 + 多席位存活面；无聚合面）"
    );

    // ================= (b) 行为走同一校验：越权/非法被拒或空转、不崩 =================
    let enemy_id =
        obs1.entities.iter().find(|e| e.owner == 0).expect("哨兵：敌方实体可见（战况面）").id;
    let tick = obs1.tick;
    let mut third = ThirdPartyBot::new(1);

    // ① 选择集含敌方单位 → 归属过滤静默跳过（空转，绝不冒充他人单位）。
    conn1
        .send(third.cmd(tick, CommandKind::Move { units: vec![enemy_id], to: GridPos { x: 5, y: 5 } }))
        .expect("发指令不应失败");
    conn1.flush_to(&mut engine).expect("越权选择集属合法提交（语义空转）");
    engine.step();
    assert_eq!(engine.world().entities[&enemy_id].move_target, None, "越权单位必须静默跳过");
    assert_eq!(engine.world().entities[&enemy_id].order, None, "越权单位不得被改写指令");

    // ② `player` 字段冒用他席位 → WrongRole（协议违规）拒绝。
    conn1
        .send(PlayerCommand {
            player: 0,
            seq: 9001,
            tick,
            kind: CommandKind::Stop { units: Vec::new() },
        })
        .expect("发指令不应失败");
    let err = conn1.flush_to(&mut engine).expect_err("冒用 player 必须被拒");
    assert!(matches!(err, BotError::Submit(SubmitError::WrongRole)), "冒用席位必须 WrongRole: {err:?}");

    // ③ 同 seq 重传 → DuplicateSeq 幂等丢弃（首条正常生效）。
    conn1
        .send(PlayerCommand { player: 1, seq: 42, tick, kind: CommandKind::Stop { units: Vec::new() } })
        .expect("发指令不应失败");
    conn1.flush_to(&mut engine).expect("首次提交应被接受");
    conn1
        .send(PlayerCommand { player: 1, seq: 42, tick, kind: CommandKind::Stop { units: Vec::new() } })
        .expect("发指令不应失败");
    let err = conn1.flush_to(&mut engine).expect_err("同 seq 重传必须被拒");
    assert!(matches!(err, BotError::Submit(SubmitError::DuplicateSeq)), "重传必须 DuplicateSeq: {err:?}");

    // ④ 旁观席位发指令 → WrongRole（旁观一律拒，与人类同构）。
    let mut conn8 = connect_memory(&mut engine, Session::spectator(8)).expect("内存连接不应失败");
    conn8
        .send(PlayerCommand { player: 8, seq: 1, tick, kind: CommandKind::Stop { units: Vec::new() } })
        .expect("发指令不应失败");
    let err = conn8.flush_to(&mut engine).expect_err("旁观发指令必须被拒");
    assert!(matches!(err, BotError::Submit(SubmitError::WrongRole)), "旁观必须 WrongRole: {err:?}");

    // ⑤ 引擎不崩、tick 照常推进（世界不因 Bot 停表）。
    let t_before = engine.world().tick;
    for t in 200..220u64 {
        engine.inject_now(t * 50);
        engine.step();
        push(&engine, &s0);
        push(&engine, &s1);
    }
    assert_eq!(engine.world().tick, t_before + 20, "非法指令不得阻塞世界推进");

    // ================= (c) 与官方 Bot 同权限（同输入同响应面）=================
    let own0 = engine.world().entities.values().find(|e| e.owner == 0).expect("席位 0 应有实体").id;
    let own1 = engine.world().entities.values().find(|e| e.owner == 1).expect("席位 1 应有实体").id;

    // 合法指令：双席位同受理、同世界效果（order 记录一致）。
    conn0
        .send(PlayerCommand {
            player: 0,
            seq: 9200,
            tick,
            kind: CommandKind::Stop { units: vec![own0] },
        })
        .expect("发指令不应失败");
    conn0.flush_to(&mut engine).expect("官方席位提交不应失败");
    conn1
        .send(PlayerCommand {
            player: 1,
            seq: 9200,
            tick,
            kind: CommandKind::Stop { units: vec![own1] },
        })
        .expect("发指令不应失败");
    conn1.flush_to(&mut engine).expect("第三方席位提交不应失败");
    engine.step();
    // E1：`Entity.order` 改为只存 `OrderSummary`（不再存 CommandKind 选择集）。
    assert_eq!(engine.world().entities[&own0].order, Some(OrderSummary::Stop), "官方席位同效果");
    assert_eq!(engine.world().entities[&own1].order, Some(OrderSummary::Stop), "第三方席位同效果");

    // 越权选择集：双席位同为空转（他人单位不动、自身不动）。
    // seq 从水位之上起（前文官方/第三方已各自发过指令，水位只前进）。
    let (mut a0, mut a1) = (ThirdPartyBot::new(0), ThirdPartyBot::new(1));
    a0.seq = 9200;
    a1.seq = 9200;
    conn0
        .send(a0.cmd(tick, CommandKind::Move { units: vec![own1], to: GridPos { x: 3, y: 3 } }))
        .expect("发指令不应失败");
    conn0.flush_to(&mut engine).expect("语义空转属合法提交");
    conn1
        .send(a1.cmd(tick, CommandKind::Move { units: vec![own0], to: GridPos { x: 3, y: 3 } }))
        .expect("发指令不应失败");
    conn1.flush_to(&mut engine).expect("语义空转属合法提交");
    engine.step();
    assert_eq!(engine.world().entities[&own1].move_target, None, "官方越权同为空转");
    assert_eq!(engine.world().entities[&own0].move_target, None, "第三方越权同为空转");

    // 越权席位冒用：双席位同为 WrongRole。
    for (conn, me) in [(&mut conn0, 0u8), (&mut conn1, 1u8)] {
        conn.send(PlayerCommand {
            player: 5,
            seq: 9300 + u64::from(me),
            tick,
            kind: CommandKind::Stop { units: Vec::new() },
        })
        .expect("发指令不应失败");
        let err = conn.flush_to(&mut engine).expect_err("冒用必须被拒");
        assert!(matches!(err, BotError::Submit(SubmitError::WrongRole)), "双席位同拒: {err:?}");
    }

    // 语义失败（建造手段类禁产）：双席位同为无世界效果（资金不动）。
    let (f0, f1) = (engine.world().players[&0].funds, engine.world().players[&1].funds);
    for (conn, me) in [(&mut conn0, 0u8), (&mut conn1, 1u8)] {
        conn.send(PlayerCommand {
            player: me,
            seq: 9400 + u64::from(me),
            tick,
            kind: CommandKind::Build { item: items::CONYARD },
        })
        .expect("发指令不应失败");
        conn.flush_to(&mut engine).expect("语义失败属合法提交（空转）");
    }
    engine.step();
    // 语义失败 = **不入队**（渐进扣款下资金会被在产条目每 tick 扣 1，故以队列为准）。
    let has_conyard = engine
        .world()
        .queues
        .values()
        .any(|q| q.iter().any(|e| e.item == items::CONYARD));
    assert!(!has_conyard, "官方席位语义失败不得入队");
    let _ = (f0, f1);

    // ================= 官方 AI 指令纪律 =================
    assert!(!official_cmds.is_empty(), "官方 AI 必须有指令产出");
    let own_ids: BTreeSet<EntityId> =
        engine.world().entities.values().filter(|e| e.owner == 0).map(|e| e.id).collect();
    let mut last = 0u64;
    for cmd in &official_cmds {
        assert!(cmd.seq > last, "seq 必须严格递增");
        last = cmd.seq;
        assert_eq!(cmd.player, 0, "指令归属本席位");
        match &cmd.kind {
            CommandKind::Move { units, .. }
            | CommandKind::Attack { units, .. }
            | CommandKind::Stop { units }
            | CommandKind::Mine { units, .. } => {
                for id in units {
                    assert!(own_ids.contains(id), "选择集只放己方单位");
                }
            }
            _ => {}
        }
        let line = serde_json::to_string(cmd).expect("序列化不应失败");
        assert!(!line.contains('\n'), "NDJSON 单行契约");
    }
}

// Task 21 决议 1：官方 AI「能采能造能推」弱水平最小功能面。
#[test]
fn test_official_bot_can_mine_build_and_push() {
    let mut engine = duel_engine();
    let s0 = Session::bot_player(0);
    let s1 = Session::bot_player(1);
    let mut conn0 = connect_memory(&mut engine, s0.clone()).expect("内存连接不应失败");
    let mut conn1 = connect_memory(&mut engine, s1.clone()).expect("内存连接不应失败");
    let mut official = OfficialBot::new(0);
    push(&engine, &s0);
    push(&engine, &s1);

    let mut milestones: BTreeMap<u32, u64> = BTreeMap::new(); // kind → 己方首见 tick
    let mut deposit_tick: Option<u64> = None; // 能采：矿车卸货入账的单 tick 正增量
    let mut prev_funds: Option<i64> = None;
    let mut attack: Option<PlayerCommand> = None;

    for t in 0..20000u64 {
        engine.inject_now(t * 50);
        if let Some(obs) = conn0.recv_obs().expect("收帧不应失败") {
            for e in obs.entities.iter().filter(|e| e.owner == 0) {
                milestones.entry(e.kind).or_insert(obs.tick);
            }
            // 能采：矿车出现后，单 tick 资金正增量 ≥ 200 = 卸货入账
            // （本场景无其它收入源：被毁退款/初始资金都不会在中途出现）。
            if milestones.contains_key(&items::MINER) {
                if let Some(prev) = prev_funds {
                    if obs.economy.funds.saturating_sub(prev) >= 200 {
                        deposit_tick.get_or_insert(obs.tick);
                    }
                }
            }
            prev_funds = Some(obs.economy.funds);

            let cmds = official.on_observation(&obs);
            for cmd in &cmds {
                if let CommandKind::Attack { units, target } = &cmd.kind {
                    // AI 的推线阈值 PUSH_MIN = 3（生产提速后更早开打；目标可能在攒到
                    // 6 之前就被打死，所以按 PUSH_MIN 断言「攒队后推敌」）。
                    let army_ok = units.len() >= 3
                        && units.iter().all(|id| {
                            obs.entities.iter().any(|e| {
                                e.id == *id
                                    && e.owner == 0
                                    && (e.kind == items::INFANTRY || e.kind == items::VEHICLE)
                            })
                        });
                    let target_enemy =
                        obs.entities.iter().any(|e| e.id == *target && e.owner == 1);
                    if army_ok && target_enemy {
                        attack.get_or_insert_with(|| cmd.clone());
                    }
                }
            }
            for cmd in cmds {
                conn0.send(cmd).expect("发指令不应失败");
            }
        }
        conn0.flush_to(&mut engine).expect("官方提交不应失败");
        let _ = drain_latest(&mut conn1); // 对手弃权（echo 占位）
        engine.step();
        push(&engine, &s0);
        push(&engine, &s1);

        if attack.is_some() && deposit_tick.is_some() {
            break;
        }
    }

    // 能造：部署链（MCV → 建造厂）+ 按序建造（电厂→精炼→兵营→车厂）+ 出矿车全落地。
    for (kind, name) in [
        (items::CONYARD, "建造厂"),
        (items::POWER_PLANT, "电厂"),
        (items::REFINERY, "精炼厂"),
        (items::BARRACKS, "兵营"),
        (items::WAR_FACTORY, "战车工厂"),
        (items::MINER, "矿车"),
    ] {
        assert!(milestones.contains_key(&kind), "官方 AI 必须产出 {name}（能造）");
    }
    // 能采：矿车入账可观测。
    assert!(deposit_tick.is_some(), "官方 AI 的矿车必须入账（能采）");
    // 能推：攒队后向敌方可见实体发起 Attack（选择集 = 己方步兵/载具 ≥ PUSH_MIN(3)）。
    assert!(attack.is_some(), "官方 AI 必须攒队后推敌（能推）");
}


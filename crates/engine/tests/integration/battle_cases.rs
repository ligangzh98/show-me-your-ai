//! 集成用例库：`battle` —— M2 对战集成与战斗回归（Task 19，M2 验收）。
//!
//! 两席位**整局对战**全链（Task 14 移动 → Task 15 战斗 → Task 16 击溃谓词 →
//! Task 17 终局裁决的串接验收）：移动接敌 → 交战/受伤 → 击毁对方建造手段 →
//! **rout 终局**（`EndState.outcome == Winner`、败方 `reason == Rout`）；
//! 另含对局**中途离场**的 `Disconnect` 终局（穿回放断言可复现，整局语境）与
//! **附录边界回归用例 1** 的整局级补测（在建厂被击毁 → 本 tick 末 rout）。
//!
//! # 对战场景（真数据表 `data/factions/first.toml`）
//!
//! 32×32 全可走/可建对战图，初始实体 id = `initial` 文件序（[`battle_map`]）：
//!
//! - 席位 0：5 辆战车（id 0..4，(6,13..17)）+ 建造手段锚点 MCV（id 5，(2,24)，远离战场）；
//! - 席位 1：**目标 MCV**（id 6，(24,14)——该席位唯一建造手段）+ 2 辆防守战车
//!   （id 7/8，(21,13)/(21,16)）。
//!
//! # 对战脚本（[`script`]，确定性：只依赖 tick 序号与固定实体 id）
//!
//! - tick 0：席位 0 五条 `Move`（成组移动接敌至集结位 (18,13..17)）；
//! - tick 120：集结到位后**同 tick 开战**——席位 0 一条五车 `Attack`（锁定敌方
//!   MCV id 6，击毁源）+ 席位 1 两条 `Attack`（防守战车分别锁定进攻方 id 0/1，
//!   交战/还击源）。
//!
//! 节奏账（vehicle：damage 30 / range 5 / cooldown 30、speed 205 ≈ 0.2 格/tick）：
//! 移动 ~60 tick 到集结位（距 MCV 锚点切比雪夫 6 = 射程外 1 格）；**守备自动索敌**
//! 在到达后随即接火（射程内最近的敌方），tick 120 的脚本 `Attack` 只是显式接管；
//! 进攻方会先打射程内的防守战车，清掉近敌后继续推进；五车火力 → MCV 击毁 →
//! **本 tick 末 rout**（唯一评估点）。期间双方互有战损（进攻方至少一支带伤/阵亡；
//! 防守方至少一支带伤/阵亡）——战损沉淀证据。
//!
//! 纪律：测试禁 `HashMap`/墙钟——容器一律 `BTree*`，时间只用逻辑 tick。

use std::collections::BTreeMap;
use std::path::PathBuf;

use engine::{
    cell_at, game_meta, has_build_means, replay, CommandKind, CommandLog, DeployState, Engine,
    EngineConfig, Entity, EntityId, Fixed, GridPos, InitialEntity, ItemId, MapData, MapState,
    MoveIntegrator, Outcome, PlayerCommand, PlayerId, PlayerResult, PlayerState, Reason, RngState,
    Ruleset, Session, Verdict, WorldState, COORD_SCALE,
};

/// 真数据表（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");

const SEED: u64 = 0x0BA7_71E5_0001;

/// 条目 ID 口径（`data/factions/first.toml`）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const INFANTRY: ItemId = 8;
const VEHICLE: ItemId = 9;

/// 战车满血（`data/factions/first.toml` item 9）：受伤沉淀断言的锚点。
// R3：载具 hp 300→550（data/factions/first.toml item 9）。
const VEHICLE_HP: i64 = 550;
/// 目标 MCV 满血（item 1）：交战掉血断言的锚点。
const MCV_HP: i64 = 1_000;

/// 对战脚本实体 id 口径（[`battle_map`] 的 `initial` 文件序）：
/// 席位 0 = 战车 0..4 + MCV 5；席位 1 = MCV 6（击毁目标 = 唯一建造手段）+ 战车 7/8。
const P0_MOVERS: [EntityId; 5] = [0, 1, 2, 3, 4];
const P0_MCV: EntityId = 5;
const P1_MCV: EntityId = 6;
const P1_DEFENDERS: [EntityId; 2] = [7, 8];

/// 对局 tick 上限（脚本节奏 ~335 tick 终局；上限只防呆）。
const BUDGET: u64 = 2_000;
/// 移动接敌指令 tick。
const T_MOVE: u64 = 0;
/// 交战指令 tick（集结到位后 5 车齐攻）。
const T_ATTACK: u64 = 120;
/// 对局中途离场 tick（战况未决：MCV 尚在场、rout 未诞生）。
const T_DISCONNECT: u64 = 200;
/// 移动接敌到位检查 tick（~60 tick 到集结位，120 交战前富余）。
const T_STAGING: u64 = 100;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

/// 32×32 全可走/可建对战图（初始实体见模块文档；id = `initial` 文件序）。
fn battle_map() -> MapData {
    let n = (32 * 32) as usize;
    MapData {
        w: 32,
        h: 32,
        walk: vec![1; n],
        build: vec![1; n],
        ore: vec![0; n],
        ore_regen_per_tick: 0,
        initial: vec![
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 13 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 14 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 15 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 16 } },
            InitialEntity { owner: 0, item: VEHICLE, at: GridPos { x: 6, y: 17 } },
            InitialEntity { owner: 0, item: MCV, at: GridPos { x: 2, y: 24 } },
            InitialEntity { owner: 1, item: MCV, at: GridPos { x: 24, y: 14 } },
            InitialEntity { owner: 1, item: VEHICLE, at: GridPos { x: 21, y: 13 } },
            InitialEntity { owner: 1, item: VEHICLE, at: GridPos { x: 21, y: 16 } },
        ],
    }
}

/// 对战脚本（tick → 本 tick 提交的 (席位, 指令) 序列；`seq` 由调用方按席位递增）。
fn script(t: u64) -> Vec<(PlayerId, CommandKind)> {
    match t {
        T_MOVE => vec![
            (0, CommandKind::Move { units: vec![0], to: GridPos { x: 18, y: 13 } }),
            (0, CommandKind::Move { units: vec![1], to: GridPos { x: 18, y: 14 } }),
            (0, CommandKind::Move { units: vec![2], to: GridPos { x: 18, y: 15 } }),
            (0, CommandKind::Move { units: vec![3], to: GridPos { x: 18, y: 16 } }),
            (0, CommandKind::Move { units: vec![4], to: GridPos { x: 18, y: 17 } }),
        ],
        T_ATTACK => vec![
            (0, CommandKind::Attack { units: P0_MOVERS.to_vec(), target: P1_MCV }),
            (1, CommandKind::Attack { units: vec![P1_DEFENDERS[0]], target: 0 }),
            (1, CommandKind::Attack { units: vec![P1_DEFENDERS[1]], target: 1 }),
        ],
        _ => vec![],
    }
}

/// 整局对战装配（`Engine::step` 全链）：可选逐 tick 落日志、可选中途离场上报。
/// 返回（引擎（终局态快照）、逐 tick 状态哈希）。
fn run_battle(
    mut log: Option<&mut CommandLog>,
    disconnect_at: Option<u64>,
) -> (Engine, Vec<[u8; 32]>) {
    let cfg = EngineConfig::default();
    let (m, r) = (battle_map(), rules());
    let mut engine = Engine::new(cfg, SEED, m, r).expect("构造引擎不应失败");
    let (s0, s1) = (Session::bot_player(0), Session::bot_player(1));
    engine.attach_session(s0.clone());
    engine.attach_session(s1.clone());
    let mut seq = [0u64; 2];
    let mut hashes = Vec::new();
    let mut t = 0u64;
    while engine.end_state().is_none() && t < BUDGET {
        if disconnect_at == Some(t) {
            engine.mark_disconnected(1);
        }
        for (p, kind) in script(t) {
            seq[p as usize] += 1;
            let s = if p == 0 { &s0 } else { &s1 };
            engine
                .submit(s, PlayerCommand { player: p, seq: seq[p as usize], tick: t, kind })
                .expect("脚本指令应入队（seq 严格递增、逻辑时钟恒 0 不触发迟到）");
        }
        engine.step();
        if let Some(log) = log.as_mut() {
            log.append_tick(engine.applied_log().last().expect("step() 必归档一条 TickRecord"))
                .expect("追加 tick 不应失败");
        }
        hashes.push(engine.state_hash());
        t += 1;
    }
    (engine, hashes)
}

/// 席位 1 全场实体总血量（含 MCV / 防守战车；用于「首次掉血」判定）。
fn p1_hp_total(engine: &Engine) -> i64 {
    engine
        .world()
        .entities
        .values()
        .filter(|e| e.owner == 1)
        .map(|e| e.hp)
        .sum()
}

fn log_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("engine_battle_cases_{name}_{}.jsonl", std::process::id()))
}

// =======================================================================
// brief Step 1 用例 1：整局对战全链（移动接敌 → 交战 → 击毁建造手段 → rout 终局）
// =======================================================================

/// `test_full_combat_rout_endgame_scenario`：两席位对战全链（穿 `Engine::step`
/// 装配）——移动接敌（tick 0 五条 `Move` 落账且真的到位）→ 交战（双方 `Attack`
/// 落账、敌方 MCV 掉血）→ 击毁对方建造手段（MCV id 6 击毁 = 该席位唯一建造手段）
/// → **rout 终局**（`EndState.outcome == Winner(0)`、败方 `reason == Rout`），
/// 且 rout 只在击毁**当 tick 末**的唯一评估点诞生；进攻方 id 0/1 带伤存活
/// （受伤沉淀）。
#[test]
fn test_full_combat_rout_endgame_scenario() {
    let (s0, s1) = (Session::bot_player(0), Session::bot_player(1));
    let mut engine =
        Engine::new(EngineConfig::default(), SEED, battle_map(), rules()).expect("构造引擎不应失败");
    engine.attach_session(s0.clone());
    engine.attach_session(s1.clone());

    let mut seq = [0u64; 2];
    let mut t = 0u64;
    let mut first_damage_tick = None;
    let mut mcv_killed_tick = None;
    while engine.end_state().is_none() && t < BUDGET {
        // 移动接敌：集结位到位检查（交战前的移动链证据）。
        if t == T_STAGING {
            for (i, id) in P0_MOVERS.iter().enumerate() {
                let e = &engine.world().entities[id];
                assert_eq!(
                    cell_at(e.pos_x, e.pos_y),
                    GridPos { x: 18, y: 13 + i as i32 },
                    "tick {T_STAGING} 前五车应各自到位集结位 (18, {})（移动接敌）",
                    13 + i
                );
            }
        }
        for (p, kind) in script(t) {
            seq[p as usize] += 1;
            let s = if p == 0 { &s0 } else { &s1 };
            engine
                .submit(s, PlayerCommand { player: p, seq: seq[p as usize], tick: t, kind })
                .expect("脚本指令应入队");
        }
        let p1_hp_before = p1_hp_total(&engine);
        let mcv_before = engine.world().entities.get(&P1_MCV).map(|e| e.hp);
        engine.step();
        // 交战/受伤：席位 1 任一实体首次掉血（新语义：进攻方会先打射程内的
        // 防守战车，不再无视近敌直扑 MCV）。
        if first_damage_tick.is_none() && p1_hp_total(&engine) < p1_hp_before {
            first_damage_tick = Some(t);
        }
        // 击毁对方建造手段 → 本 tick 末 rout（唯一评估点纪律）。
        if mcv_before.is_some() && engine.world().entities.get(&P1_MCV).is_none() {
            mcv_killed_tick = Some(t);
            let end = engine.end_state().expect("击毁建造手段后本 tick 末应 rout 终局");
            assert_eq!(end.outcome, Outcome::Winner(0), "击溃 = 败方负、胜方席位 0");
            assert_eq!(
                end.detail[&1],
                PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout },
                "败方 reason == Rout"
            );
            assert_eq!(
                end.detail[&0],
                PlayerResult { verdict: Verdict::Win, reason: Reason::Rout },
                "胜方 reason 记终局缘由（对手败因首项 = Rout）"
            );
        }
        t += 1;
    }

    // 全链各环节的收束断言。
    let end = engine.end_state().expect("对战必须以 rout 终局收束（不得跑到预算尽）");
    assert_eq!(end.outcome, Outcome::Winner(0));
    assert!(
        mcv_killed_tick.is_some(),
        "敌方建造手段（MCV id {P1_MCV}）必须被击毁（rout 的因）"
    );
    assert!(
        first_damage_tick.is_some() && first_damage_tick <= Some(T_ATTACK + 20),
        "交战开火必须发生在交战指令后随即（首掉血 {:?}）",
        first_damage_tick
    );

    // 移动/交战指令落账（`applied` = 注入世界的指令）。
    let rec0 = &engine.applied_log()[T_MOVE as usize];
    assert_eq!(rec0.applied.len(), 5, "tick {T_MOVE}：5 条成组 Move 全落账（移动接敌）");
    for (i, cmd) in rec0.applied.iter().enumerate() {
        assert_eq!(
            cmd.kind,
            CommandKind::Move { units: vec![i as u64], to: GridPos { x: 18, y: 13 + i as i32 } },
            "移动接敌：单位 {i} 的 Move 进日志"
        );
    }
    let rec_atk = &engine.applied_log()[T_ATTACK as usize];
    assert_eq!(
        rec_atk.applied,
        vec![
            PlayerCommand {
                player: 0,
                seq: 6,
                tick: T_ATTACK,
                kind: CommandKind::Attack { units: P0_MOVERS.to_vec(), target: P1_MCV },
            },
            PlayerCommand {
                player: 1,
                seq: 1,
                tick: T_ATTACK,
                kind: CommandKind::Attack { units: vec![P1_DEFENDERS[0]], target: 0 },
            },
            PlayerCommand {
                player: 1,
                seq: 2,
                tick: T_ATTACK,
                kind: CommandKind::Attack { units: vec![P1_DEFENDERS[1]], target: 1 },
            },
        ],
        "交战：五车齐攻 + 防守方还击指令全落账（规范序 = (player, seq)）"
    );

    // 战损沉淀：**守备自动索敌 + 有序攻击先打近敌**让双方一接触就互相开火——
    // 进攻方至少一支带伤或阵亡，防守方至少一支带伤/阵亡。
    let mut attacker_loss = 0;
    for id in [0u64, 1, 2, 3, 4] {
        match engine.world().entities.get(&id) {
            Some(e) if e.hp < VEHICLE_HP => attacker_loss += 1,
            None => attacker_loss += 1,
            _ => {}
        }
    }
    assert!(attacker_loss >= 1, "进攻方必须有战损（守备自动索敌还击）");
    // 新语义：进攻方会先打射程内的防守战车（而不是穿过它们直扑 MCV），
    // 防守方因此至少被打伤/击毁一支。
    let mut defender_loss = 0;
    for id in P1_DEFENDERS {
        match engine.world().entities.get(&id) {
            Some(e) if e.hp < VEHICLE_HP => defender_loss += 1,
            None => defender_loss += 1,
            _ => {}
        }
    }
    assert!(defender_loss >= 1, "防守方必须有战损（被近距还击优先攻击）");

    // 击溃口径：败方无任何建造手段、胜方建造手段无恙（非平局）。
    assert!(
        !has_build_means(engine.world(), engine.rules(), 1),
        "败方（席位 1）已无任何建造手段（击溃谓词成立）"
    );
    assert!(
        has_build_means(engine.world(), engine.rules(), 0),
        "胜方（席位 0）建造手段无恙（MCV id {P0_MCV} 未参战）"
    );
    assert!(engine.world().entities.contains_key(&P0_MCV), "胜方 MCV 在场");
}

// =======================================================================
// brief Step 1 用例 2：对局中途离场 → 终局 reason == Disconnect（穿 replay 复现）
// =======================================================================

/// `test_disconnect_in_middle_game_produce_disconnect_reason`：整局对战语境下
/// 对局**中途** `mark_disconnected` → 终局 `reason == Disconnect`（离场发生在
/// 战况未决的中途：敌方 MCV 尚在场、rout 未诞生）；离场事件入该 tick 账本
/// （回放可见），**穿 replay 断言可复现**——逐 tick 哈希全等 + 终局 `EndState`
/// 完全相等（Task 17 已有单机制用例，本用例侧重整局语境）。
#[test]
fn test_disconnect_in_middle_game_produce_disconnect_reason() {
    let path = log_path("disconnect");
    let cfg = EngineConfig::default();
    let (m, r) = (battle_map(), rules());
    let mut log_w =
        CommandLog::create(&path, &game_meta(SEED, &cfg, &m, &r, &engine::TeamAssignment::ffa(2))).expect("创建日志不应失败");
    let (engine, hashes) = run_battle(Some(&mut log_w), Some(T_DISCONNECT));
    drop(log_w);

    let end = engine.end_state().expect("对局中途离场应终局");
    assert_eq!(end.outcome, Outcome::Winner(0), "崩溃/投降永远不能赢——离场是败因");
    assert_eq!(
        end.detail[&1],
        PlayerResult { verdict: Verdict::Lose, reason: Reason::Disconnect },
        "离场方 reason == Disconnect"
    );
    assert_eq!(
        end.detail[&0],
        PlayerResult { verdict: Verdict::Win, reason: Reason::Disconnect },
        "胜方 reason 记终局缘由（对手败因首项 = Disconnect）"
    );

    // 整局语境：离场在战况未决的中途（rout 尚未诞生——敌方建造手段仍在场）。
    assert!(
        engine.world().entities.contains_key(&P1_MCV),
        "对局中途（MCV 尚在场、战况未决）离场"
    );
    assert_eq!(
        engine.applied_log().len(),
        T_DISCONNECT as usize + 1,
        "对局在离场 tick 收束（终局冻结后停跑）"
    );

    // 离场事件入该 tick 账本（回放可见）。
    let rec = &engine.applied_log()[T_DISCONNECT as usize];
    assert_eq!(rec.tick, T_DISCONNECT);
    assert_eq!(rec.disconnected, vec![1], "离场事件必须记入该 tick 的账本（随 append_tick 落盘）");

    // 穿 replay 断言可复现（整局语境）：逐 tick 哈希全等 + 终局 EndState 相等。
    let meta = game_meta(SEED, &cfg, &m, &r, &engine::TeamAssignment::ffa(2));
    let log = CommandLog::open(&path, &meta).expect("日志应可加载（头部/完整性校验通过）");
    let out = replay(&log, &cfg, &m, &r).expect("回放不应失败");
    assert_eq!(out.hashes, hashes, "回放必须逐 tick 哈希全等（整局对战日志）");
    assert_eq!(
        out.end_state,
        engine.end_state().cloned(),
        "回放重建离场事件 → 终局 EndState 完全相等（含 reason=Disconnect）"
    );

    let _ = std::fs::remove_file(&path);
}

// =======================================================================
// 附录边界回归用例 1（整局级补测）：在建厂被击毁 → 本 tick 末 rout
// =======================================================================

/// 附录《边界回归用例》1 的整局级最小集成用例：MCV 部署 → 在建厂**被击毁**
///（不生成 MCV 实体），无任何建造手段 → **本 tick 末** `rout` 判负。
///
/// 单元层已有 `test_under_construction_destroyed_disappear_no_mcv`（mcv_state）
/// 与 `test_rout_check_includes_under_construction_factory`（rout_judge）；
/// 本用例补「整局语境」：战斗击毁发生在 `Engine::step` ② 相位、rout 在同一 tick
/// 末 ③ 唯一评估点判负（无抢跑）。
#[test]
fn test_under_construction_factory_destroyed_same_tick_rout() {
    let r = rules();
    let w = world(
        0,
        vec![
            mcv(P0_MCV, 0, 2, 2),                        // A 建造手段无恙（防双败平局干扰）
            attacker(2, 0, 6, 2, 3),                      // A 步兵已锁定 B 的在建厂（射程 4 内）
            conyard_under_construction(3, 1, 10, 2, 15),  // B 唯一建造手段：在建、残血
        ],
        (0, 0),
    );
    let mut e = Engine::new_with_world(EngineConfig::default(), w, blank_map(16, 16), r.clone())
        .expect("构造引擎不应失败");
    assert!(e.end_state().is_none(), "击杀发生前不产生终局（唯一评估点，无抢跑）");

    e.step(); // ② 交战击杀 → ③ tick 末裁决

    // 在建厂被击毁：实体直接消失、**不生成 MCV 实体**（部署链被致命打断）。
    assert!(e.world().entities.get(&3).is_none(), "在建厂应已在本 tick ② 被击毁");
    assert!(
        !e.world().entities.values().any(|x| x.owner == 1),
        "不生成 MCV 实体（B 零实体 = 无任何建造手段）"
    );
    assert!(!has_build_means(e.world(), &r, 1), "击溃条件成立（无建造厂/无 MCV/无队列）");

    // 本 tick 末 rout 判负。
    let end = e.end_state().expect("本 tick 末应 rout 终局");
    assert_eq!(end.outcome, Outcome::Winner(0), "B 被击溃 → B 负、A 胜");
    assert_eq!(
        end.detail[&1],
        PlayerResult { verdict: Verdict::Lose, reason: Reason::Rout },
        "败方 reason == Rout（本 tick 末判负）"
    );
    assert_eq!(end.detail[&0], PlayerResult { verdict: Verdict::Win, reason: Reason::Rout });
}

// -----------------------------------------------------------------------
// 附录用例 1 最小夹具（预置世界；`pos` = 占地矩形左上角格）
// -----------------------------------------------------------------------

/// 全可走/可建小地图（引擎构造必填地形真源）。
fn blank_map(w: u32, h: u32) -> MapData {
    let n = (w * h) as usize;
    MapData { w, h, walk: vec![1; n], build: vec![1; n], ore: vec![0; n], ore_regen_per_tick: 0, initial: Vec::new() }
}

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

/// 可机动基地车（建造手段）。
fn mcv(id: EntityId, owner: PlayerId, gx: i64, gy: i64) -> Entity {
    ent(id, owner, MCV, gx, gy, MCV_HP, Some(DeployState::McvMobile))
}

/// 在建建造厂（部署链在建态；残血 = 一枪可杀）。
fn conyard_under_construction(id: EntityId, owner: PlayerId, gx: i64, gy: i64, hp: i64) -> Entity {
    ent(
        id,
        owner,
        CONYARD,
        gx,
        gy,
        hp,
        Some(DeployState::BuildingUnderConstruction { progress: 30, from_item: MCV, orig: GridPos { x: gx as i32, y: gy as i32 } }),
    )
}

/// 步兵（非建造手段；带交战目标——tick 中间击杀在建厂的驱动源）。
fn attacker(id: EntityId, owner: PlayerId, gx: i64, gy: i64, target: EntityId) -> Entity {
    let mut e = ent(id, owner, INFANTRY, gx, gy, 125, None);
    e.attack_target = Some(target);
    e
}

/// 双席位世界（tick 与资金显式可控；`players` 恰两席 = 1v1 不变量）。
fn world(tick: u64, entities: Vec<Entity>, funds: (i64, i64)) -> WorldState {
    let mut ents = BTreeMap::new();
    for e in entities {
        ents.insert(e.id, e);
    }
    WorldState {
        tick,
        rng: RngState(0),
        players: BTreeMap::from([
            (0, PlayerState { funds: funds.0 }),
            (1, PlayerState { funds: funds.1 }),
        ]),
        entities: ents,
        queues: BTreeMap::new(),
        map: MapState::new(0, 0, Vec::new(), BTreeMap::new()),
        pending_placement: Vec::new(),
        primary_producer: BTreeMap::new(),
        next_entity_id: 4,
    }
}

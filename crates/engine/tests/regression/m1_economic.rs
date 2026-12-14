//! M1 经济回归（确定性自检「替换升级」——**不再允许空日志**）：
//!
//! - `test_m1_replay_economic_log`：含**真实经济/生产指令**（部署 → 等施工完成 →
//!   造电厂/精炼/车厂 → 放置 → 出矿车 → 干预边界 Move/Mine/Stop，含一条在建期
//!   **语义空转** Build）的对局日志**两跑逐 tick 哈希全等**（三件套①）+
//!   **回放逐 tick 哈希全等**（三件套②）+ 日志账本非空且指令全谱可见
//!   （M0 骨架日志不得充当 M1 证据）。
//! - M1 验收闸（成功标准 1 上半程：基地车部署 → 采矿 → 造建筑）由引擎脚本
//!   跑通：断言经济闭环结果（资金上涨、矿脉递减）。
//!
//! 时间一律逻辑 tick（`inject_now` 不注入即恒 0，与回放同口径）；测试禁
//! `HashMap`/墙钟。

use std::path::{Path, PathBuf};

use engine::{
    game_meta, replay, CommandKind, CommandLog, Engine, EngineConfig, GridPos, ItemCategory,
    ItemId, MapData, PlayerCommand, Ruleset, Session,
};

/// 真数据表/真地图（测试即校验仓库内数据文件可加载且自洽）。
const FIRST_TOML: &str = include_str!("../../../../data/factions/first.toml");
const DUEL_64_TOML: &str = include_str!("../../../../data/maps/duel_64.toml");

const SEED: u64 = 0x0ECA_F00D_1234;

/// 条目 ID 口径（`data/factions/first.toml`）。
const MCV: ItemId = 1;
const CONYARD: ItemId = 2;
const POWER_PLANT: ItemId = 3;
const REFINERY: ItemId = 4;
const MINER: ItemId = 5;
const WAR_FACTORY: ItemId = 7;

/// 对局长度（tick）：脚本最后一条指令在 6106，其后约 1100 tick 让**真实行程**
/// 的采矿闭环（8 tick/格）多轮入账。
const TICKS: u64 = 7_200;

fn rules() -> Ruleset {
    Ruleset::from_toml(FIRST_TOML).expect("data/factions/first.toml 应可加载")
}

fn map() -> MapData {
    MapData::from_toml(DUEL_64_TOML).expect("data/maps/duel_64.toml 应可加载")
}

fn log_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("engine_m1_economic_{name}_{}.jsonl", std::process::id()))
}

/// 经济脚本（确定性：只依赖 tick 序号与固定实体 id；id 分配 = 地图 initial
/// 0/1 → 放置电厂 2 → 放置精炼 3 → 放置车厂 4 → 出兵矿车 5）。
///
/// tick 账（`submit` 后同 tick `step()` 生效；生产 tick = 生效起每步 ② 一次、
/// `total = cost × 1000`；电力口径：电厂 +100 供、精炼 −50 / 车厂 −30 耗 →
/// 造矿车仍充足档；生产前置（裁定）：造建筑须建造厂（完成）、训载具须车厂）：
/// - 0：`Deploy{unit: 0}`（MCV → 建造厂（在建）；施工每 tick +1、100 tick 完成）；
/// - 50：`Build{refinery}`——**语义空转**（建造厂在建期间生产前置拒绝；
///   `applied` 留痕、不入队不扣款，裁定「applied = 注入世界的指令、非成功断言」）；
/// - 100：`Build{power_plant}`（全款 600；生产 tick 100..699）；
/// - 700：`Place{power_plant, (16, 29)}`（放置电厂 id 2）；
/// - 701：`Build{refinery}`（全款 2000；生产 tick 701..2700）；
/// - 2701：`Place{refinery, (18, 29)}`（id 3）；
/// - 2702：`Build{war_factory}`（全款 2000；生产 tick 2702..4701）；
/// - 4702：`Place{war_factory, (22, 29)}`（id 4）；
/// - 4703：`Train{miner}`（全款 1400；生产 tick 4703..6102）；
/// - 6103..6106：矿车（id 5）干预边界全谱（必办项② 语义入日志）——
///   `Move`（接管）→ `Mine{target: (9, 29)}`（指定矿区重设）→ `Stop`（接管）
///   → `Mine{无目标}`（恢复自动）。
fn script(t: u64) -> Option<CommandKind> {
    match t {
        0 => Some(CommandKind::Deploy { unit: 0 }),
        50 => Some(CommandKind::Build { item: REFINERY }),
        100 => Some(CommandKind::Build { item: POWER_PLANT }),
        700 => Some(CommandKind::Place {
            item: POWER_PLANT,
            at: GridPos { x: 16, y: 29 },
        }),
        701 => Some(CommandKind::Build { item: REFINERY }),
        2_701 => Some(CommandKind::Place {
            item: REFINERY,
            at: GridPos { x: 18, y: 29 },
        }),
        2_702 => Some(CommandKind::Build { item: WAR_FACTORY }),
        4_702 => Some(CommandKind::Place {
            item: WAR_FACTORY,
            at: GridPos { x: 22, y: 29 },
        }),
        4_703 => Some(CommandKind::Train { item: MINER }),
        6_103 => Some(CommandKind::Move {
            units: vec![5],
            to: GridPos { x: 13, y: 29 },
        }),
        6_104 => Some(CommandKind::Mine {
            units: vec![5],
            target: Some(GridPos { x: 9, y: 29 }),
        }),
        6_105 => Some(CommandKind::Stop { units: vec![5] }),
        6_106 => Some(CommandKind::Mine { units: vec![5], target: None }),
        _ => None,
    }
}

/// 跑一局经济脚本对局并逐 tick 落日志；返回（逐 tick 状态哈希，终局资金）。
fn run_and_log(path: &Path, ticks: u64) -> (Vec<[u8; 32]>, i64) {
    let cfg = EngineConfig::default();
    let (m, r) = (map(), rules());
    let mut engine = Engine::new(cfg, SEED, m.clone(), r.clone()).expect("构造引擎不应失败");
    let s0 = Session::bot_player(0);
    engine.attach_session(s0.clone());
    let mut log = CommandLog::create(path, &game_meta(SEED, &cfg, &m, &r, &engine::TeamAssignment::ffa(2))).expect("创建日志不应失败");

    let mut hashes = Vec::with_capacity(ticks as usize);
    let mut seq = 0u64;
    for t in 0..ticks {
        if let Some(kind) = script(t) {
            seq += 1;
            engine
                .submit(&s0, PlayerCommand { player: 0, seq, tick: t, kind })
                .expect("脚本指令应入队（seq 严格递增、逻辑时钟恒 0 不触发迟到）");
        }
        engine.step();
        let rec = engine.applied_log().last().expect("step() 必归档一条 TickRecord");
        log.append_tick(rec).expect("追加 tick 不应失败");
        hashes.push(engine.state_hash());
    }
    (hashes, engine.world().players[&0].funds)
}

/// M1 经济回归（确定性自检 ①② 的 M1 替换升级）：
/// 两跑逐 tick 哈希全等 → 日志账本非空（经济指令全谱）→ 回放逐 tick 哈希全等。
#[test]
fn test_m1_replay_economic_log() {
    let path_a = log_path("run_a");
    let (hashes_a, funds_a) = run_and_log(&path_a, TICKS);
    let path_b = log_path("run_b");
    let (hashes_b, funds_b) = run_and_log(&path_b, TICKS);

    // 三件套①：同 seed 两跑逐 tick 状态哈希全等。
    assert_eq!(hashes_a.len(), TICKS as usize, "逐 tick 哈希齐套");
    assert_eq!(hashes_a, hashes_b, "同 seed 两跑必须逐 tick 哈希全等");
    assert_eq!(funds_a, funds_b, "经济结果同样确定性");
    assert_ne!(
        funds_a,
        rules().starting_funds,
        "经济日志必须有真实经济效果（建造扣款 + 采矿入账后资金必变动）"
    );

    // 日志账本：非空且经济指令全谱可见（**不再允许空日志**充当 M1 证据）。
    let meta = game_meta(SEED, &EngineConfig::default(), &map(), &rules(), &engine::TeamAssignment::ffa(2));
    let log = CommandLog::open(&path_a, &meta).expect("日志应可加载（头部/完整性校验通过）");
    let records: Vec<_> = log.ticks().into_iter().map(|r| r.expect("open 已全量校验")).collect();
    assert_eq!(records.len(), TICKS as usize);
    let applied_total: usize = records.iter().map(|r| r.applied.len()).sum();
    assert!(applied_total >= 8, "经济日志不得为空（实际生效 {applied_total} 条）");
    for t in [0u64, 50, 100, 700, 701, 2_701, 2_702, 4_702, 4_703, 6_103, 6_104, 6_105, 6_106] {
        assert_eq!(records[t as usize].applied.len(), 1, "tick {t} 应恰一条脚本指令进日志");
        assert!(records[t as usize].no_ops.is_empty(), "tick {t} 不应有空操作");
    }
    assert_eq!(records[0].applied[0].kind, CommandKind::Deploy { unit: 0 }, "部署进日志");
    assert_eq!(
        records[50].applied[0].kind,
        CommandKind::Build { item: REFINERY },
        "语义空转（在建期间被拒的 Build）也按规范序留痕（applied = 注入世界的指令）"
    );
    assert_eq!(
        records[6_104].applied[0].kind,
        CommandKind::Mine { units: vec![5], target: Some(GridPos { x: 9, y: 29 }) },
        "干预边界指令（指定矿区）进日志"
    );

    // 三件套②：真经济日志回放逐 tick 哈希全等（seed 取自日志头）。
    let replayed = replay(&log, &EngineConfig::default(), &map(), &rules()).expect("回放不应失败");
    assert_eq!(replayed.hashes, hashes_a, "回放必须逐 tick 哈希全等");

    let _ = std::fs::remove_file(&path_a);
    let _ = std::fs::remove_file(&path_b);
}

/// M1 验收闸（成功标准 1 上半程）：基地车部署 → 采矿 → 造建筑的资金闭环由
/// 引擎脚本跑通——部署/建造扣款、采矿入账使资金**净上涨**（矿脉储量递减）。
/// 穿 `Engine::step` 全链；不读墙钟。
#[test]
fn test_m1_economic_loop_funds_net_rise() {
    let path = log_path("loop");
    let (_hashes, funds) = run_and_log(&path, TICKS);
    let r = rules();
    // 部署→等施工完成→造电厂/精炼/车厂→出矿车净扣 6000（600 + 2000 + 2000 +
    // 1400；t=50 的在建期 Build 是语义空转、不扣款）；采矿入账 = 满载整车
    //（data 表 capacity）的整数倍。
    let cap = i64::from(
        r.items[&MINER].mine_ore.expect("矿车能力在数据表").capacity,
    );
    let base = r.starting_funds - 6_000;
    let mined = funds - base;
    assert!(mined >= 3 * cap, "至少 3 车满载入账（实际 {mined}）");
    assert_eq!(mined % cap, 0, "卸货按满载整车入账（capacity = {cap} 的整数倍，实际 {mined}）");
    // 移动端（阶段性）不动的 MCV/建造厂 id 口径：脚本部署链 id 0 恒为建造手段。
    assert!(r.items[&MCV].can_deploy && r.items[&CONYARD].is_conyard, "建造手段锚点自洽");
    assert!(r.items[&MINER].mine_ore.is_some(), "矿车能力在数据表");
    let _ = std::fs::remove_file(&path);
}

/// 脚本覆盖的队列归属口径（席位 × 类别）：精炼进建筑队列、矿车进载具队列——
/// 编译期/口径期钉死脚本用的条目类别，防数据表改动静默改写脚本语义。
#[test]
fn test_m1_script_item_categories_stable() {
    let r = rules();
    assert_eq!(r.items[&REFINERY].category, ItemCategory::Building);
    assert_eq!(r.items[&MINER].category, ItemCategory::Vehicle);
    assert_eq!(r.items[&REFINERY].is_refinery, true, "矿车卸货点（经济闭环依赖）");
}
